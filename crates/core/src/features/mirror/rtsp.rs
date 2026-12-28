//! Wi-Fi Display sink negotiation, adapted from HyperClix's WFD receiver (MIT).
//! The *phone* sends the first OPTIONS and the SETUP trigger.
use crate::Result;
use anyhow::{Context, bail, ensure};
use std::collections::BTreeMap;
use tokio::{io::AsyncWriteExt, net::TcpStream};

pub(super) struct Message {
    start: String,
    headers: BTreeMap<String, String>,
    body: String,
}

pub(super) fn parse(buffer: &mut Vec<u8>) -> Result<Option<Message>> {
    let head = buffer.windows(4).position(|w| w == b"\r\n\r\n");
    ensure!(
        head.unwrap_or(buffer.len()) <= 65536,
        "RTSP header too large"
    );
    let Some(head) = head else { return Ok(None) };
    let mut lines = std::str::from_utf8(&buffer[..head])?.split("\r\n");
    let start = lines.next().context("empty RTSP message")?.to_owned();
    let headers: BTreeMap<_, _> = lines
        .filter_map(|s| s.split_once(':'))
        .map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_owned()))
        .collect();
    let len = headers
        .get("content-length")
        .map(|s| s.parse::<usize>())
        .transpose()?
        .unwrap_or(0);
    ensure!(len <= 1024 * 1024, "RTSP body too large");
    let end = head + 4 + len;
    if buffer.len() < end {
        return Ok(None);
    }
    let body = String::from_utf8_lossy(&buffer[head + 4..end]).into_owned();
    buffer.drain(..end);
    Ok(Some(Message {
        start,
        headers,
        body,
    }))
}

fn parameters(query: &str, port: u16) -> String {
    let mut body = String::new();
    for line in query.lines() {
        let name = line.split(':').next().unwrap_or("").trim();
        let ports;
        let value = match name {
            "wfd_client_rtp_ports" => {
                ports = format!("RTP/AVP/UDP;unicast {port} 0 mode=play");
                &ports
            }
            "wfd_video_formats" => {
                "28 00 03 1f 00000020 00000000 00000000 00 0000 0000 00 none none"
            }
            // WFD source capability exchange requires audio formats. Only the
            // video PES is forwarded to the decoder; no audio focus is requested.
            "wfd_audio_codecs" => "AAC 00000001 00",
            "wfd_audio_codecs_v2" => "0 2 0 0",
            "wfd_content_protection"
            | "wfd_display_edid"
            | "wfd_uibc_capability"
            | "wfd_standby_resume_capability"
            | "wfd_3d_video_formats" => "none",
            "wfd_coupled_sink" => "00 none",
            "wfd_connector_type" => "05",
            "wfd_uibc_setting" => "disable",
            _ => continue,
        };
        body.push_str(&format!("{name}: {value}\r\n"));
    }
    body
}

async fn send(
    socket: &mut TcpStream,
    start: &str,
    cseq: u32,
    headers: &str,
    body: &str,
) -> Result<()> {
    let content = if body.is_empty() {
        ""
    } else {
        "Content-Type: text/parameters\r\n"
    };
    let data = format!(
        "{start}\r\nCSeq: {cseq}\r\n{headers}{content}Content-Length: {}\r\n\r\n{body}",
        body.len()
    );
    socket.write_all(data.as_bytes()).await?;
    Ok(())
}

pub(super) struct Rtsp {
    port: u16,
    url: String,
    seq: u32,
    setup: Option<u32>,
    play: Option<u32>,
    session: Option<String>,
}

impl Rtsp {
    pub(super) fn new(port: u16, url: String) -> Self {
        Self {
            port,
            url,
            seq: 0,
            setup: None,
            play: None,
            session: None,
        }
    }

    pub(super) async fn session_request(
        &mut self,
        socket: &mut TcpStream,
        method: &str,
        body: &str,
    ) -> Result<()> {
        if let Some(session) = &self.session {
            self.seq += 1;
            send(
                socket,
                &format!("{method} {} RTSP/1.0", self.url),
                self.seq,
                &format!("Session: {session}\r\n"),
                body,
            )
            .await?;
        }
        Ok(())
    }

    pub(super) async fn keyframe(&mut self, socket: &mut TcpStream) -> Result<()> {
        self.session_request(socket, "SET_PARAMETER", "wfd_idr_request\r\n")
            .await
    }

    pub(super) async fn handle(&mut self, socket: &mut TcpStream, message: Message) -> Result<()> {
        let cseq = message
            .headers
            .get("cseq")
            .context("missing RTSP CSeq")?
            .parse::<u32>()?;
        let mut start = message.start.split_whitespace();
        let method = start.next().context("invalid RTSP request")?;
        if method.starts_with("RTSP/") {
            // Optional IDR requests can be rejected without interrupting PLAY.
            if Some(cseq) == self.setup || Some(cseq) == self.play {
                ensure!(
                    start.next() == Some("200"),
                    "手机拒绝投屏：{}",
                    message.start
                );
                if Some(cseq) == self.setup {
                    let id = message
                        .headers
                        .get("session")
                        .and_then(|v| v.split(';').next())
                        .filter(|v| !v.is_empty() && !v.contains(['\r', '\n']))
                        .context("invalid RTSP Session")?;
                    self.session = Some(id.to_owned());
                    self.session_request(socket, "PLAY", "").await?;
                    self.play = Some(self.seq);
                } else {
                    self.keyframe(socket).await?;
                }
            }
            return Ok(());
        }

        let mut headers = "";
        let mut body = String::new();
        let mut trigger = "";
        match method {
            "OPTIONS" => {
                headers = "Public: org.wfa.wfd1.0, OPTIONS, GET_PARAMETER, SET_PARAMETER\r\n"
            }
            "GET_PARAMETER" => body = parameters(&message.body, self.port),
            "SET_PARAMETER" => {
                for (name, value) in message.body.lines().filter_map(|line| line.split_once(':')) {
                    match name.trim() {
                        "wfd_presentation_URL" => {
                            self.url = value
                                .split_whitespace()
                                .next()
                                .context("empty WFD presentation URL")?
                                .to_string()
                        }
                        "wfd_trigger_method" => trigger = value.trim(),
                        _ => {}
                    }
                }
            }
            _ => {}
        }
        send(socket, "RTSP/1.0 200 OK", cseq, headers, &body).await?;
        if method == "OPTIONS" && self.seq == 0 {
            self.seq += 1;
            send(
                socket,
                "OPTIONS * RTSP/1.0",
                self.seq,
                "Require: org.wfa.wfd1.0\r\n",
                "",
            )
            .await?;
        } else if trigger == "SETUP" && self.setup.is_none() {
            self.seq += 1;
            self.setup = Some(self.seq);
            send(
                socket,
                &format!("SETUP {} RTSP/1.0", self.url),
                self.seq,
                &format!(
                    "Transport: RTP/AVP/UDP;unicast;client_port={}-{}\r\n",
                    self.port,
                    self.port + 1
                ),
                "",
            )
            .await?;
        } else if method == "TEARDOWN" || trigger == "TEARDOWN" {
            self.session = None;
            bail!("手机已停止视频流");
        }
        Ok(())
    }
}
