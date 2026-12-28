//! Each ConnectedPeer owns one mailbox. Replacing/removing the peer drops its
//! only sender, so a reconnected phone never inherits the previous desktop.
use super::decoder;
use crate::mcp::{self, Key, Reply, Tool};
use anyhow::{Context, Result, bail, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use egui::ColorImage;
use mi_core::{
    MirrorScreen, Session,
    discovery::DeviceEndpoint,
    mirror::{NavKey, TouchAction},
};
use serde_json::{Value, json};
use std::{net::SocketAddrV4, sync::Arc, time::Duration};
use tokio::{
    sync::{mpsc, oneshot, watch},
    task::JoinHandle,
    time::{Instant, sleep_until, timeout},
};

type Job = (Tool, Reply);
type Latest = Result<Option<Arc<ColorImage>>, String>;

#[derive(Default)]
pub struct Headless {
    commands: Option<mpsc::Sender<Job>>,
}

impl Headless {
    pub fn submit(&mut self, session: &Session, ep: &DeviceEndpoint, tool: Tool, reply: Reply) {
        let tx = self.commands.get_or_insert_with(|| {
            let (tx, rx) = mpsc::channel(1);
            tokio::spawn(run(session.clone(), ep.clone(), rx));
            tx
        });
        if let Err(e) = tx.try_send((tool, reply)) {
            let (_, reply) = e.into_inner();
            let _ = reply.send(Err(anyhow::anyhow!("投屏操作繁忙，请稍后重试")));
        }
    }
}

// Serialize whole gestures, including Down..Up, across independent MCP clients.
async fn run(session: Session, ep: DeviceEndpoint, mut commands: mpsc::Receiver<Job>) {
    let peer = SocketAddrV4::new(ep.ip, ep.port);
    let mut active: Option<Desktop> = None;
    loop {
        let next = if let Some(desktop) = active.as_mut() {
            tokio::select! {
                biased;
                _ = &mut desktop.decoder => {
                    // The phone ended CAST, or FFmpeg exited while we were idle.
                    let _ = desktop.screen.close().await;
                    active = None;
                    continue;
                }
                next = commands.recv() => next,
            }
        } else {
            commands.recv().await
        };
        let Some((tool, mut reply)) = next else { break };
        if commands.is_closed() || session.is_closed() {
            let _ = reply.send(Err(anyhow::anyhow!("手机已断开连接")));
            break;
        }
        if reply.is_closed() {
            continue;
        }
        if matches!(tool, Tool::PhoneStopMirror {}) {
            let result = if let Some(desktop) = active.take() {
                desktop.close().await
            } else {
                Ok(())
            };
            let _ = reply.send(result.map(|()| mcp::text(json!({"peer":peer,"stopped":true}))));
            continue;
        }
        let desktop = match &mut active {
            Some(desktop) => desktop,
            None => match tokio::select! {
                _ = reply.closed() => continue,
                result = Desktop::open(&session) => result,
            } {
                Ok(desktop) => active.insert(desktop),
                Err(error) => {
                    let _ = reply.send(Err(error));
                    continue;
                }
            },
        };
        if !commands.is_closed() && !reply.is_closed() && !session.is_closed() {
            let _ = reply.send(desktop.perform(tool, peer, &ep.name).await);
        }
    }
    if let Some(desktop) = active {
        let _ = desktop.close().await;
    }
}

struct Desktop {
    screen: MirrorScreen,
    frames: watch::Receiver<Latest>,
    stop: oneshot::Sender<()>,
    decoder: JoinHandle<()>,
}

impl Desktop {
    async fn open(session: &Session) -> Result<Self> {
        let screen = timeout(Duration::from_secs(15), MirrorScreen::open_desktop(session))
            .await
            .context("等待手机确认投屏超时")??;
        let source = decoder::Source::Headless(screen.subscribe_video()?);
        let (tx, frames) = watch::channel(Ok(None));
        let (stop, stopped) = oneshot::channel();
        let decoder = tokio::spawn(async move {
            let result = decoder::decode(source, stopped, |image| {
                let _ = tx.send_replace(Ok(image.map(Arc::new)));
            })
            .await;
            if let Err(error) = result {
                let _ = tx.send_replace(Err(error.to_string()));
            }
        });
        Ok(Self {
            screen,
            frames,
            stop,
            decoder,
        })
    }

    async fn close(self) -> Result<()> {
        drop(self.stop);
        let (worker, closed) = tokio::join!(self.decoder, self.screen.close());
        worker?;
        closed
    }

    async fn perform(&mut self, tool: Tool, peer: SocketAddrV4, device: &str) -> Result<Value> {
        // Pixel inputs refer to the returned JPEG, not to the (often larger)
        // logical CAST canvas. The core transforms normalized input to that canvas.
        let size = match &*self.frames.borrow() {
            Ok(Some(image)) => (image.width() as u32, image.height() as u32),
            Ok(None) => self.screen.config().size(),
            Err(error) => bail!("{error}"),
        };
        match tool {
            Tool::PhoneScreenshot { wait_ms } => {
                let wait = millis(wait_ms, 5000., 0., 15000.);
                let image = timeout(wait, self.frames.wait_for(|f| !matches!(f, Ok(None))))
                    .await
                    .context("等待手机画面超时，请稍后重试")?
                    .context("视频流已关闭")?
                    .clone()
                    .map_err(anyhow::Error::msg)?
                    .context("暂无手机画面")?;
                // Keep only one decoded frame. JPEG work is off the daemon runtime,
                // and only paid for when an MCP client actually requests it.
                let name = device.to_owned();
                return tokio::task::spawn_blocking(move || screenshot(&image, peer, &name))
                    .await?;
            }
            Tool::PhoneNav { key } => {
                self.screen
                    .send_nav_key(match key {
                        Key::Back => NavKey::Back,
                        Key::Home => NavKey::Home,
                        Key::Recents => NavKey::Recents,
                    })
                    .await?;
            }
            Tool::PhoneTap { x, y } => {
                let point = normalize((x, y), size)?;
                self.gesture(point, point, Duration::from_millis(40), 0)
                    .await?;
            }
            Tool::PhoneLongPress { x, y, duration_ms } => {
                let point = normalize((x, y), size)?;
                self.gesture(point, point, millis(duration_ms, 600., 100., 3000.), 0)
                    .await?;
            }
            Tool::PhoneSwipe {
                x1,
                y1,
                x2,
                y2,
                duration_ms,
                steps,
            } => {
                // A pixel swipe may start at (1,1); don't mix units mid-gesture.
                let pixels = [x1, y1, x2, y2].iter().any(|&v| v > 1.);
                let start = point((x1, y1), size, pixels)?;
                let end = point((x2, y2), size, pixels)?;
                let duration = millis(duration_ms, 300., 50., 3000.);
                let steps = steps.unwrap_or(10.).round().clamp(1., 100.) as u32;
                self.gesture(start, end, duration, steps).await?;
            }
            _ => bail!("无效的投屏操作"),
        }
        Ok(mcp::text(json!({"peer":peer, "ok":true})))
    }

    async fn gesture(
        &self,
        start: (f32, f32),
        end: (f32, f32),
        duration: Duration,
        steps: u32,
    ) -> Result<()> {
        self.screen
            .send_touch(TouchAction::Down, start.0, start.1)
            .await?;
        let began = Instant::now();
        let mut last = start;
        for i in 1..=steps {
            sleep_until(began + duration * i / steps).await;
            let t = i as f32 / steps as f32;
            let (x, y) = (
                start.0 + (end.0 - start.0) * t,
                start.1 + (end.1 - start.1) * t,
            );
            if let Err(e) = self.screen.send_touch(TouchAction::Move, x, y).await {
                let _ = self
                    .screen
                    .send_touch(TouchAction::Up, last.0, last.1)
                    .await;
                return Err(e);
            }
            last = (x, y);
        }
        sleep_until(began + duration).await;
        self.screen.send_touch(TouchAction::Up, end.0, end.1).await
    }
}

fn millis(value: Option<f64>, default: f64, min: f64, max: f64) -> Duration {
    Duration::from_millis(value.unwrap_or(default).round().clamp(min, max) as u64)
}

fn normalize((x, y): (f64, f64), size: (u32, u32)) -> Result<(f32, f32)> {
    point((x, y), size, x > 1. || y > 1.)
}

fn point((x, y): (f64, f64), (w, h): (u32, u32), pixels: bool) -> Result<(f32, f32)> {
    let (x, y) = if pixels {
        (x / f64::from(w), y / f64::from(h))
    } else {
        (x, y)
    };
    ensure!(
        (0.0..=1.).contains(&x) && (0.0..=1.).contains(&y),
        "触控坐标超出画面范围"
    );
    Ok((x as f32, y as f32))
}

fn screenshot(image: &ColorImage, peer: SocketAddrV4, device: &str) -> Result<Value> {
    let [width, height] = image.size;
    let mut rgb = Vec::with_capacity(width * height * 3);
    for pixel in &image.pixels {
        rgb.extend_from_slice(&[pixel.r(), pixel.g(), pixel.b()]);
    }
    let mut jpeg = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 85).encode(
        &rgb,
        width as u32,
        height as u32,
        image::ExtendedColorType::Rgb8,
    )?;
    let meta =
        json!({"peer":peer,"device":device,"width":width,"height":height,"landscape":width>height});
    Ok(json!({"content":[
        {"type":"image","mimeType":"image/jpeg","data":STANDARD.encode(jpeg)},
        {"type":"text","text":meta.to_string()}
    ]}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn phone_tap_normalizes_pairs_using_screenshot_dimensions() {
        let size = (480, 1080);
        assert_eq!(normalize((0.25, 1.), size).unwrap(), (0.25, 1.));
        assert_eq!(normalize((120., 540.), size).unwrap(), (0.25, 0.5));
        assert_eq!(normalize((1., 540.), size).unwrap(), (1. / 480., 0.5));
        assert!(normalize((481., 2.), size).is_err());
        assert!(normalize((-1., 0.), size).is_err());
        assert_eq!(millis(None, 600., 100., 3000.).as_millis(), 600);
        assert_eq!(millis(Some(9000.), 600., 100., 3000.).as_millis(), 3000);
    }

    #[test]
    fn jpeg_and_metadata_match_decoded_frame() {
        let frame = ColorImage::new([48, 32], egui::Color32::RED);
        let output = screenshot(&frame, "127.0.0.1:123".parse().unwrap(), "手机").unwrap();
        let items = &output["content"];
        assert_eq!(items[0]["mimeType"], "image/jpeg");
        let bytes = STANDARD.decode(items[0]["data"].as_str().unwrap()).unwrap();
        let image = image::load_from_memory_with_format(&bytes, image::ImageFormat::Jpeg)
            .unwrap()
            .to_rgb8();
        assert_eq!(image.dimensions(), (48, 32));
        assert!(image.get_pixel(0, 0)[0] > 245);
        let meta: Value = serde_json::from_str(items[1]["text"].as_str().unwrap()).unwrap();
        assert_eq!(
            meta,
            json!({"peer":"127.0.0.1:123","device":"手机","width":48,"height":32,"landscape":true})
        );
    }
}
