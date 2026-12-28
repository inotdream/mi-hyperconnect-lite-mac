//! The daemon keeps the existing authenticated Lyra session. A private inherited
//! socket carries only this window's compressed video and input, never broadcast IPC.
mod decoder;
mod headless;
pub use headless::Headless;
mod window;

use anyhow::{Context, Result, bail, ensure};
use mi_core::{
    MirrorScreen, Session,
    mirror::{MouseAction, NavKey, TouchAction, VideoChunk, VideoCodec},
};
use serde::{Deserialize, Serialize};
use std::{
    net::SocketAddrV4,
    os::{
        fd::{AsFd, OwnedFd},
        unix::net::UnixStream as StdStream,
    },
    process::Stdio,
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    net::UnixStream,
    process::Command,
    time::timeout,
};
pub use window::open_window;

#[derive(Debug, Serialize, Deserialize, PartialEq)]
enum Input {
    Touch(TouchAction, f32, f32),
    Scroll(MouseAction, f32, f32),
    Nav(NavKey),
}

pub async fn launch(peer: SocketAddrV4, session: Option<Session>) -> Result<()> {
    let (host, window) = StdStream::pair()?;
    host.set_nonblocking(true)?;
    let host = UnixStream::from_std(host)?;
    let mut child = Command::new(std::env::current_exe()?)
        .arg("--mirror")
        .arg(peer.to_string())
        .arg("--mirror-pipe")
        .stdin(Stdio::from(OwnedFd::from(window)))
        .spawn()?;
    let (mut input, mut output) = host.into_split();
    let result = async {
        let session = session.context("手机未连接，请在设备列表中重新连接")?;
        let screen = tokio::select! {
            result = MirrorScreen::open_desktop(&session) => result?,
            // No input is enabled until the first frame. EOF cancels a pending open.
            _ = input.read_u8() => return Ok(()),
        };
        let mut stream = screen.subscribe_video()?;
        let relay = tokio::select! {
            r = forward_input(&mut input, &screen) => r,
            r = async {
                while let Some(frame) = stream.recv().await {
                    timeout(Duration::from_secs(5), write_video(&mut output, &frame)).await??;
                }
                Ok(())
            } => r,
        };
        let close = screen.close().await;
        relay.and(close)
    }
    .await;
    if let Err(error) = result {
        let message = format!("{error:#}");
        let _ = timeout(Duration::from_secs(1), async {
            output.write_u8(0).await?;
            output.write_u32(message.len() as u32).await?;
            output.write_all(message.as_bytes()).await
        })
        .await;
    }
    drop(output);
    drop(input);
    child.wait().await?;
    Ok(())
}

async fn forward_input(reader: &mut (impl AsyncRead + Unpin), screen: &MirrorScreen) -> Result<()> {
    loop {
        let len = reader.read_u16().await? as usize;
        ensure!(len <= 512, "无效的投屏输入");
        let mut bytes = vec![0; len];
        reader.read_exact(&mut bytes).await?;
        match serde_json::from_slice(&bytes)? {
            Input::Touch(action, x, y) => screen.send_touch(action, x, y).await?,
            Input::Scroll(action, x, y) => screen.send_mouse(action, x, y, 0, 1).await?,
            Input::Nav(key) => screen.send_nav_key(key).await?,
        }
    }
}

async fn write_video(output: &mut (impl AsyncWrite + Unpin), chunk: &VideoChunk) -> Result<()> {
    let mut header = [0; 13];
    header[0] = match chunk.codec {
        VideoCodec::H264 => 1,
        VideoCodec::Hevc => 2,
    };
    header[1..5].copy_from_slice(&(chunk.data.len() as u32).to_be_bytes());
    header[5..9].copy_from_slice(&chunk.size.0.to_be_bytes());
    header[9..].copy_from_slice(&chunk.size.1.to_be_bytes());
    output.write_all(&header).await?;
    output.write_all(&chunk.data).await?;
    Ok(())
}

async fn read_video(input: &mut (impl AsyncRead + Unpin)) -> Result<VideoChunk> {
    let tag = input.read_u8().await.context("投屏连接已断开")?;
    let len = input.read_u32().await? as usize;
    ensure!(len <= 128 * 1024, "无效的视频分片长度");
    let mut data = vec![0; len];
    let codec = match tag {
        0 => {
            input.read_exact(&mut data).await?;
            bail!("{}", String::from_utf8_lossy(&data));
        }
        1 => VideoCodec::H264,
        2 => VideoCodec::Hevc,
        _ => bail!("无法识别的视频流"),
    };
    let size = (input.read_u32().await?, input.read_u32().await?);
    input.read_exact(&mut data).await?;
    Ok(VideoChunk { codec, size, data })
}

fn inherited_stream() -> Result<UnixStream> {
    let stream = StdStream::from(std::io::stdin().as_fd().try_clone_to_owned()?);
    stream.set_nonblocking(true)?;
    Ok(UnixStream::from_std(stream)?)
}
