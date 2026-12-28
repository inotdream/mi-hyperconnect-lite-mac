//! One decoder per desktop. Keep only the latest decoded image, never skip
//! arbitrary compressed packets (the next picture may depend on them).
use super::{Input, inherited_stream, read_video};
use anyhow::{Context, Result, bail, ensure};
use egui::ColorImage;
use mi_core::mirror::{VideoChunk, VideoCodec};
use std::{path::Path, process::Stdio, time::Duration};
use tokio::{
    io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    process::{Child, Command},
    sync::{mpsc, oneshot},
    time::timeout,
};

fn spawn(codec: VideoCodec, headless: bool) -> Result<Child> {
    let binary = ["/opt/homebrew/bin/ffmpeg", "/usr/local/bin/ffmpeg"]
        .into_iter()
        .find(|path| Path::new(path).is_file())
        .unwrap_or("ffmpeg");
    let format = match codec {
        VideoCodec::H264 => "h264",
        VideoCodec::Hevc => "hevc",
    };
    // Don't use -fflags nobuffer: it can discard the first probed IDR. PAM
    // adds a tiny size header to raw RGBA, so coded and phone canvas sizes
    // need not agree. No guessing frame offsets across a resolution change.
    Command::new(binary)
        .args([
            "-nostdin",
            "-hide_banner",
            "-loglevel",
            "error",
            "-probesize",
            "32",
            "-analyzeduration",
            "0",
            "-flags",
            "low_delay",
            "-threads",
            "1",
            "-f",
            format,
            "-i",
            "pipe:0",
            "-an",
            "-sn",
            "-dn",
        ])
        .args(if headless {
            // Bound both the retained image and the base64 response. Never upscale.
            &[
                "-vf",
                "scale='min(1080,iw)':'min(1080,ih)':force_original_aspect_ratio=decrease",
            ][..]
        } else {
            &[]
        })
        .args([
            "-fps_mode",
            "passthrough",
            "-pix_fmt",
            "rgba",
            "-c:v",
            "pam",
            "-threads",
            "1",
            "-flush_packets",
            "1",
            "-f",
            "image2pipe",
            "pipe:1",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .context("无法启动 FFmpeg，请先运行 brew install ffmpeg")
}

async fn image(reader: &mut (impl AsyncBufRead + Unpin)) -> Result<ColorImage> {
    let mut header = String::new();
    loop {
        let start = header.len();
        let n = (&mut *reader).take(256).read_line(&mut header).await?;
        ensure!(n > 0 && header.len() <= 256, "FFmpeg 输出中断");
        if header[start..].trim_end() == "ENDHDR" {
            break;
        }
    }
    let field = |name: &str| -> Option<usize> {
        header
            .lines()
            .find_map(|line| line.strip_prefix(name))?
            .parse()
            .ok()
    };
    let width = field("WIDTH ").context("无效的视频宽度")?;
    let height = field("HEIGHT ").context("无效的视频高度")?;
    ensure!(
        header.starts_with("P7\n")
            && field("DEPTH ") == Some(4)
            && field("MAXVAL ") == Some(255)
            && (1..=8192).contains(&width)
            && (1..=8192).contains(&height)
            && width * height <= 16 * 1024 * 1024,
        "无效的 RGBA 图像"
    );
    let mut rgba = vec![0; width * height * 4];
    reader.read_exact(&mut rgba).await?;
    // YUV video is opaque: unmultiplied and premultiplied RGBA coincide.
    Ok(ColorImage::from_rgba_premultiplied([width, height], &rgba))
}

pub(super) enum Source {
    Window(tokio::net::unix::OwnedReadHalf),
    Headless(mpsc::Receiver<VideoChunk>),
}

impl Source {
    async fn next(&mut self) -> Result<VideoChunk> {
        match self {
            Self::Window(reader) => read_video(reader).await,
            Self::Headless(receiver) => receiver.recv().await.context("手机已结束投屏"),
        }
    }
}

pub(super) async fn decode(
    mut input: Source,
    mut stop: oneshot::Receiver<()>,
    mut present: impl FnMut(Option<ColorImage>),
) -> Result<()> {
    let mut first = tokio::select! {
        _ = &mut stop => return Ok(()),
        result = timeout(Duration::from_secs(50), input.next()) =>
            result.context("等待手机视频流超时")??,
    };
    loop {
        let mut ffmpeg = spawn(first.codec, matches!(input, Source::Headless(_)))?;
        let mut writer = ffmpeg.stdin.take().context("无法打开解码输入")?;
        let mut output = BufReader::new(ffmpeg.stdout.take().context("无法打开解码输出")?);
        let pump = async {
            writer.write_all(&first.data).await?;
            loop {
                let chunk = input.next().await?;
                if (chunk.codec, chunk.size) != (first.codec, first.size) {
                    return Ok::<_, anyhow::Error>(Some(chunk));
                }
                writer.write_all(&chunk.data).await?;
            }
        };
        let receive = async {
            present(Some(
                timeout(Duration::from_secs(8), image(&mut output))
                    .await
                    .context("视频解码超时")??,
            ));
            loop {
                present(Some(image(&mut output).await?));
            }
        };
        let result = tokio::select! {
            _ = &mut stop => Ok(None),
            r = pump => r,
            r = receive => r,
        };
        // Reap before replacing the pipe or allowing eframe to exit.
        let _ = ffmpeg.start_kill();
        ffmpeg.wait().await?;
        match result? {
            Some(next) => {
                present(None);
                first = next;
            }
            None => return Ok(()),
        }
    }
}

pub(super) async fn run(
    mut controls: mpsc::UnboundedReceiver<Input>,
    stop: oneshot::Receiver<()>,
    mut present: impl FnMut(ColorImage),
) -> Result<()> {
    let (reader, mut writer) = inherited_stream()?.into_split();
    let send = async {
        while let Some(event) = controls.recv().await {
            let bytes = serde_json::to_vec(&event)?;
            writer.write_u16(bytes.len().try_into()?).await?;
            writer.write_all(&bytes).await?;
        }
        bail!("投屏控制已关闭")
    };
    // Even if writing input fails, take the same explicit kill-and-wait path.
    let (cancel, cancelled) = oneshot::channel();
    let decoder = decode(Source::Window(reader), cancelled, |frame| {
        if let Some(image) = frame {
            present(image);
        }
    });
    tokio::pin!(decoder);
    let result = tokio::select! {
        result = &mut decoder => return result,
        _ = stop => Ok(()),
        result = send => result,
    };
    drop(cancel);
    decoder.await?;
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mirror::write_video;

    #[tokio::test]
    async fn pam_frames_are_sized_by_decoder_not_control_canvas() {
        let mut data =
            b"P7\nWIDTH 2\nHEIGHT 1\nDEPTH 4\nMAXVAL 255\nTUPLTYPE RGB_ALPHA\nENDHDR\n".to_vec();
        data.extend([255, 0, 0, 255, 0, 0, 255, 255]);
        let mut input = data.as_slice();
        let frame = image(&mut input).await.unwrap();
        assert_eq!(frame.size, [2, 1]);
        assert_eq!(frame.pixels, [egui::Color32::RED, egui::Color32::BLUE]);
        assert!(image(&mut input).await.is_err());
        assert!(
            image(&mut &b"P7\nWIDTH 500000\nHEIGHT 1\nDEPTH 4\nMAXVAL 255\nENDHDR\n"[..])
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn socket_framing_survives_split_writes_and_rotation() {
        let (mut reader, mut writer) = tokio::io::duplex(5);
        let send = async {
            for (codec, size) in [
                (VideoCodec::H264, (720, 1280)),
                (VideoCodec::Hevc, (1280, 720)),
            ] {
                write_video(
                    &mut writer,
                    &VideoChunk {
                        codec,
                        size,
                        data: vec![0, 0, 1, 42],
                    },
                )
                .await
                .unwrap();
            }
        };
        let receive = async {
            let a = read_video(&mut reader).await.unwrap();
            let b = read_video(&mut reader).await.unwrap();
            assert_eq!((a.codec, a.size), (VideoCodec::H264, (720, 1280)));
            assert_eq!((b.codec, b.size), (VideoCodec::Hevc, (1280, 720)));
            assert_eq!(b.data, [0, 0, 1, 42]);
        };
        tokio::join!(send, receive);
    }
}
