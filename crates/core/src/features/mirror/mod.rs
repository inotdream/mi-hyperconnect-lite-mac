//! Desktop mirroring. CAST carries control only; WFD uses its own RTSP/RTP sockets.
mod rtsp;
mod transport;
mod video;

use crate::{
    Result, Session,
    protocol::messages::mirror::{
        FrameDecoder, ScreenCommand, ScreenUpdate, TYPE_SCREEN, key_input, mouse_input, screen_ack,
    },
    session::{Channel, ChannelEvent},
};
use anyhow::{Context, bail, ensure};
use prost::Message;
use serde::{Deserialize, Serialize};
use std::{net::Ipv4Addr, sync::Mutex, time::Duration};
use tokio::{
    sync::{broadcast, mpsc, oneshot, watch},
    task::JoinHandle,
    time::timeout,
};
pub use video::{VideoChunk, VideoCodec};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ScreenConfiguration {
    pub phone_ip: Ipv4Addr,
    pub port: u16,
    pub session_id: u64,
    pub screen_id: u32,
    pub width: u32,
    pub height: u32,
    pub landscape: bool,
    pub configuration: u32,
}

impl ScreenConfiguration {
    fn pending(phone_ip: Ipv4Addr) -> Self {
        Self {
            phone_ip,
            port: 0,
            session_id: 0,
            screen_id: 0,
            width: 0,
            height: 0,
            landscape: false,
            configuration: 0,
        }
    }

    fn ready(&self) -> bool {
        !matches!(self.configuration, 3 | 7) && self.port != 0 && self.width > 0 && self.height > 0
    }

    /// CAST is shared. Desktop is display zero; virtual app screens and ACK echoes
    /// must neither affect our geometry nor elicit another ACK.
    fn apply(&mut self, update: ScreenUpdate) -> Result<bool> {
        if update.update_flag() != 0 || update.screen_id() != self.screen_id {
            return Ok(false);
        }
        self.configuration = update.configuration();
        if update.session_id() != 0 {
            self.session_id = update.session_id();
        }
        if update.port() != 0 {
            self.port = update.port().try_into().context("无效的投屏端口")?;
        }
        if update.width() != 0 {
            self.width = update.width();
        }
        if update.height() != 0 {
            self.height = update.height();
        }
        if let Some(landscape) = update.landscape {
            self.landscape = landscape;
        } else if update.width() != 0 && update.height() != 0 {
            self.landscape = self.width > self.height;
        }
        Ok(true)
    }

    /// Some builds keep portrait dimensions when only the rotation flag changes.
    pub fn size(&self) -> (u32, u32) {
        if self.landscape != (self.width > self.height) {
            (self.height, self.width)
        } else {
            (self.width, self.height)
        }
    }

    fn mouse(
        &self,
        action: MouseAction,
        x: f32,
        y: f32,
        state: u32,
        scroll: i32,
    ) -> Result<Vec<u8>> {
        ensure!(
            self.ready() && x.is_finite() && y.is_finite(),
            "无效的触控坐标"
        );
        let (w, h) = self.size();
        let pixel = |n: f32, extent: u32| {
            ((n.clamp(0.0, 1.0) * extent as f32).round() as u32).min(extent - 1) as i32
        };
        Ok(mouse_input(
            self.session_id,
            self.screen_id,
            action as u32,
            state,
            pixel(x, w),
            pixel(y, h),
            scroll,
        ))
    }

    fn key(&self, key: NavKey, down: bool) -> Vec<u8> {
        key_input(self.session_id, self.screen_id, key as u32, 0, down)
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub enum TouchAction {
    Down,
    Move,
    Up,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[repr(u32)]
pub enum MouseAction {
    LeftDown = 0,
    LeftUp = 1,
    RightDown = 2,
    RightUp = 3,
    Move = 5,
    WheelForward = 6,
    WheelBackward = 7,
    WheelLeft = 8,
    WheelRight = 9,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[repr(u32)]
pub enum NavKey {
    Back = 4,
    Home = 3,
    Recents = 187,
}

impl TouchAction {
    fn mouse(self) -> (MouseAction, u32) {
        match self {
            Self::Down => (MouseAction::LeftDown, 1),
            Self::Move => (MouseAction::Move, 1),
            Self::Up => (MouseAction::LeftUp, 0),
        }
    }
}

#[derive(Default)]
struct DesktopSlot;

pub struct MirrorScreen {
    channel: Channel,
    config: watch::Receiver<ScreenConfiguration>,
    video: Mutex<Option<mpsc::Receiver<VideoChunk>>>,
    stop: watch::Sender<bool>,
    worker: tokio::sync::Mutex<Option<JoinHandle<Result<()>>>>,
}

impl MirrorScreen {
    fn check_desktop_link(kind: Option<crate::LinkKind>) -> Result<()> {
        if kind == Some(crate::LinkKind::Ble) {
            bail!("当前仅通过蓝牙连接，投屏需要手机与 Mac 连接同一 Wi-Fi（或连手机热点）");
        }
        Ok(())
    }

    pub async fn open_desktop(session: &Session) -> Result<Self> {
        Self::check_desktop_link(session.link_kind())?;
        let slot = session.extension::<tokio::sync::Mutex<DesktopSlot>>();
        let lease = slot.try_lock_owned().context("该设备已在投屏")?;
        let channel = session.open_cast().await?;
        let events = channel.subscribe();
        let (config, rx) = watch::channel(ScreenConfiguration::pending(channel.peer_ip()));
        let (video, frames) = mpsc::channel(64);
        let (ready, opened) = oneshot::channel();
        let (stop, mut stopped) = watch::channel(false);
        let cast = channel.clone();
        let session = session.clone();
        let worker = tokio::spawn(async move {
            let _lease = lease;
            let mut media = None;
            let mut changes = config.subscribe();
            let reader = read_cast(&cast, events, &config);
            tokio::pin!(reader);
            let mut reader_done = false;
            let result = tokio::select! {
                _ = stopped.changed() => Ok(()),
                r = &mut reader => {
                    reader_done = true;
                    r
                },
                r = async {
                    let cfg = *timeout(Duration::from_secs(12),
                        changes.wait_for(ScreenConfiguration::ready))
                        .await.context("等待手机确认投屏超时")??;
                    let stream = media.insert(transport::Wfd::connect(cast.local_ip(), cfg).await?);
                    let _ = ready.send(());
                    stream.run(changes, video).await
                } => r,
            };
            // The worker owns cleanup even if the caller cancels open or drops the handle.
            let cfg = *config.borrow();
            let close = async {
                if cfg.port != 0 && !matches!(cfg.configuration, 3 | 7) && !cast.is_closed() {
                    let cmd = ScreenCommand::Close {
                        session_id: cfg.session_id,
                        screen_id: cfg.screen_id,
                    };
                    timeout(Duration::from_secs(2), cast.send(&cmd.encode())).await??;
                    // send() acknowledges enqueue into KCP. Give the phone time
                    // to reply ON_HIDE before retiring the underlying transport.
                    if !reader_done {
                        let _ = timeout(Duration::from_secs(2), &mut reader).await;
                    }
                }
                Ok(())
            };
            let (sent, ()) = tokio::join!(close, async {
                if let Some(mut stream) = media {
                    stream.teardown().await;
                }
            });
            let released = session.close_mirror_cast(&cast).await;
            result.and(sent).and(released)
        });
        let screen = Self {
            channel,
            config: rx,
            video: Mutex::new(Some(frames)),
            stop,
            worker: tokio::sync::Mutex::new(Some(worker)),
        };
        if opened.await.is_err() {
            screen.close().await?;
            bail!("投屏启动中断");
        }
        Ok(screen)
    }

    pub fn config(&self) -> ScreenConfiguration {
        *self.config.borrow()
    }

    pub fn subscribe_config(&self) -> watch::Receiver<ScreenConfiguration> {
        self.config.clone()
    }

    /// One ordered Annex-B byte stream per desktop. Buffer the first parameter
    /// sets even when the phone starts sending before the decoder subscribes.
    pub fn subscribe_video(&self) -> Result<mpsc::Receiver<VideoChunk>> {
        crate::common::lock_or_recover(&self.video, "mirror.video")
            .take()
            .context("视频流已被订阅")
    }

    pub async fn send_touch(&self, action: TouchAction, x_norm: f32, y_norm: f32) -> Result<()> {
        let (action, state) = action.mouse();
        self.send_mouse(action, x_norm, y_norm, state, 0).await
    }

    pub async fn send_mouse(
        &self,
        action: MouseAction,
        x_norm: f32,
        y_norm: f32,
        state: u32,
        scroll: i32,
    ) -> Result<()> {
        let bytes = self.config().mouse(action, x_norm, y_norm, state, scroll)?;
        self.channel.send(&bytes).await
    }

    pub async fn send_nav_key(&self, key: NavKey) -> Result<()> {
        let cfg = self.config();
        for down in [true, false] {
            self.channel.send(&cfg.key(key, down)).await?;
        }
        Ok(())
    }

    pub async fn close(&self) -> Result<()> {
        self.stop.send_replace(true);
        let mut worker = self.worker.lock().await;
        if let Some(task) = worker.as_mut() {
            let result = task.await?;
            worker.take();
            return result;
        }
        Ok(())
    }
}

async fn read_cast(
    channel: &Channel,
    mut events: broadcast::Receiver<ChannelEvent>,
    config: &watch::Sender<ScreenConfiguration>,
) -> Result<()> {
    channel.send(&ScreenCommand::Desktop.encode()).await?;
    let mut decoder = FrameDecoder::default();
    loop {
        let data = match events.recv().await? {
            ChannelEvent::Data(data) => data,
            ChannelEvent::Closed(reason) => bail!("投屏连接已关闭：{reason}"),
        };
        for frame in decoder.feed(&data)? {
            if frame.message_type != TYPE_SCREEN {
                continue;
            }
            let update = ScreenUpdate::decode(frame.payload.as_slice())?;
            let mut cfg = *config.borrow();
            if !cfg.apply(update)? {
                continue;
            }
            config.send_replace(cfg);
            match cfg.configuration {
                1 => {
                    channel
                        .send(&screen_ack(cfg.session_id, cfg.screen_id))
                        .await?
                }
                3 => bail!("手机已结束投屏"),
                7 => bail!("手机投屏数量已达上限"),
                _ => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::messages::mirror::{
        InputMsg, MouseInputMsg, ScreenAckMsg, ScreenCommandMsg, TYPE_INPUT, TYPE_MOUSE,
        TYPE_SCREEN_COMMAND, frame_msg,
    };

    #[test]
    fn open_desktop_rejects_ble_before_acquiring_cast() {
        use crate::LinkKind;
        assert_eq!(
            MirrorScreen::check_desktop_link(Some(LinkKind::Ble))
                .unwrap_err()
                .to_string(),
            "当前仅通过蓝牙连接，投屏需要手机与 Mac 连接同一 Wi-Fi（或连手机热点）"
        );
        for kind in [LinkKind::Lan, LinkKind::Direct] {
            MirrorScreen::check_desktop_link(Some(kind)).unwrap();
        }
    }

    fn desktop() -> ScreenConfiguration {
        let mut cfg = ScreenConfiguration::pending(Ipv4Addr::LOCALHOST);
        cfg.apply(ScreenUpdate {
            session_id: Some(42),
            port: Some(7236),
            width: Some(1080),
            height: Some(2400),
            ..Default::default()
        })
        .unwrap();
        cfg
    }

    #[test]
    fn partial_updates_filter_other_screens_acks_and_terminal_states() {
        let mut cfg = desktop();
        for (screen, flag) in [(1, 0), (0, 1)] {
            assert!(
                !cfg.apply(ScreenUpdate {
                    screen_id: Some(screen),
                    update_flag: Some(flag),
                    configuration: Some(3),
                    ..Default::default()
                })
                .unwrap()
            );
            assert_eq!(cfg, desktop());
        }
        cfg.apply(ScreenUpdate {
            configuration: Some(1),
            landscape: Some(true),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(cfg.size(), (2400, 1080));
        assert_eq!((cfg.port, cfg.session_id), (7236, 42));
        cfg.apply(ScreenUpdate {
            width: Some(1920),
            height: Some(864),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(cfg.size(), (1920, 864));
        assert!(cfg.ready());
        for kind in [3, 7] {
            cfg.apply(ScreenUpdate {
                configuration: Some(kind),
                ..Default::default()
            })
            .unwrap();
            assert!(!cfg.ready());
        }
        assert!(
            cfg.apply(ScreenUpdate {
                port: Some(65536),
                ..Default::default()
            })
            .is_err()
        );
    }

    #[test]
    fn touches_clamp_to_the_rotated_canvas_and_encode_button_state() {
        let mut cfg = desktop();
        for (touch, xy, expected) in [
            (TouchAction::Down, (0.5, 0.5), (0, 1, 540, 1200)),
            (TouchAction::Move, (-0.1, 1.2), (5, 1, 0, 2399)),
            (TouchAction::Up, (1., 0.), (1, 0, 1079, 0)),
        ] {
            let (action, state) = touch.mouse();
            let msg = cfg.mouse(action, xy.0, xy.1, state, 0).unwrap();
            assert_eq!(msg[0], TYPE_MOUSE);
            let m = MouseInputMsg::decode(&msg[5..]).unwrap();
            assert_eq!((m.action(), m.state(), m.x(), m.y()), expected);
            assert_eq!(m.session_id(), 42);
        }
        cfg.landscape = true;
        let msg = cfg.mouse(MouseAction::WheelBackward, 1., 1., 0, 1).unwrap();
        let wheel = MouseInputMsg::decode(&msg[5..]).unwrap();
        assert_eq!(
            (wheel.action(), wheel.x(), wheel.y(), wheel.scroll()),
            (7, 2399, 1079, 1)
        );
        assert!(cfg.mouse(MouseAction::Move, f32::NAN, 0., 1, 0).is_err());
    }

    #[test]
    fn fragmented_cast_frames_open_update_ack_navigation_and_close() {
        let cfg = desktop();
        let mut bytes = ScreenCommand::Desktop.encode();
        bytes.extend(frame_msg(
            TYPE_SCREEN,
            &ScreenUpdate {
                configuration: Some(1),
                ..Default::default()
            },
        ));
        bytes.extend(screen_ack(cfg.session_id, cfg.screen_id));
        for key in [NavKey::Back, NavKey::Home, NavKey::Recents] {
            bytes.extend(cfg.key(key, true));
            bytes.extend(cfg.key(key, false));
        }
        bytes.extend(
            ScreenCommand::Close {
                session_id: cfg.session_id,
                screen_id: cfg.screen_id,
            }
            .encode(),
        );
        let mut decoder = FrameDecoder::default();
        let frames: Vec<_> = bytes
            .chunks(3)
            .flat_map(|b| decoder.feed(b).unwrap())
            .collect();
        assert_eq!(frames.len(), 10);
        assert_eq!(frames[0].message_type, TYPE_SCREEN_COMMAND);
        assert_eq!(
            ScreenCommandMsg::decode(&frames[0].payload[..])
                .unwrap()
                .command(),
            4
        );
        assert_eq!(
            ScreenUpdate::decode(&frames[1].payload[..])
                .unwrap()
                .configuration(),
            1
        );
        let ack = ScreenAckMsg::decode(&frames[2].payload[..]).unwrap();
        assert_eq!((ack.session_id(), ack.update_flag()), (42, 1));
        for (i, frame) in frames[3..9].iter().enumerate() {
            assert_eq!(frame.message_type, TYPE_INPUT);
            let input = InputMsg::decode(&frame.payload[..]).unwrap();
            let key = input.key.unwrap();
            assert_eq!((key.code(), key.down()), ([4, 3, 187][i / 2], i % 2 == 0));
        }
        let close = ScreenCommandMsg::decode(&frames[9].payload[..]).unwrap();
        assert_eq!((close.session_id(), close.command()), (42, 0));
    }
}
