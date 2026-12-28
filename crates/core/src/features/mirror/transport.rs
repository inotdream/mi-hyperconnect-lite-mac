//! Phone-initiated WFD negotiation on an outbound TCP connection, with
//! adjacent even/odd UDP ports for MPEG-TS over RTP and receiver reports.
use super::{ScreenConfiguration, VideoChunk, rtsp, video::Demux};
use crate::Result;
use anyhow::{Context, bail, ensure};
use std::{
    net::Ipv4Addr,
    time::{Duration, Instant},
};
use tokio::{
    io::AsyncReadExt,
    net::{TcpSocket, TcpStream, UdpSocket},
    sync::{mpsc, watch},
    time::timeout,
};

pub(super) struct Wfd {
    local: Ipv4Addr,
    tcp: TcpStream,
    rtp: UdpSocket,
    rtcp: UdpSocket,
    rtsp: rtsp::Rtsp,
    config: ScreenConfiguration,
}

async fn bind_pair(local: Ipv4Addr) -> Result<(UdpSocket, UdpSocket)> {
    for _ in 0..16 {
        let first = UdpSocket::bind((local, 0)).await?;
        let port = first.local_addr()?.port();
        match UdpSocket::bind((local, port ^ 1)).await {
            Ok(second) if port.is_multiple_of(2) => return Ok((first, second)),
            Ok(second) => return Ok((second, first)),
            Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => continue,
            Err(e) => return Err(e.into()),
        }
    }
    bail!("无法分配连续的 RTP/RTCP 端口")
}

impl Wfd {
    pub(super) async fn connect(local: Ipv4Addr, config: ScreenConfiguration) -> Result<Self> {
        let socket = TcpSocket::new_v4()?;
        socket.bind((local, 0).into())?;
        let addr = (config.phone_ip, config.port).into();
        let tcp = timeout(Duration::from_secs(5), socket.connect(addr))
            .await
            .context("连接手机视频流超时")??;
        tcp.set_nodelay(true)?;
        let (rtp, rtcp) = bind_pair(local).await?;
        let rtsp = rtsp::Rtsp::new(
            rtp.local_addr()?.port(),
            format!("rtsp://{addr}/wfd1.0/streamid=0"),
        );
        Ok(Self {
            local,
            tcp,
            rtp,
            rtcp,
            rtsp,
            config,
        })
    }

    pub(super) async fn teardown(&mut self) {
        let _ = timeout(
            Duration::from_secs(1),
            self.rtsp.session_request(&mut self.tcp, "TEARDOWN", ""),
        )
        .await;
    }

    pub(super) async fn run(
        &mut self,
        mut changes: watch::Receiver<ScreenConfiguration>,
        video: mpsc::Sender<VideoChunk>,
    ) -> Result<()> {
        let mut input = Vec::new();
        let mut tcp = vec![0; 8192];
        let mut packet = vec![0; 65536];
        let mut report = vec![0; 2048];
        let mut demux = Demux::default();
        let mut next = None;
        let mut recover_after = Instant::now();
        loop {
            tokio::select! {
                n = self.tcp.read(&mut tcp) => {
                    let n = n?;
                    ensure!(n > 0, "手机已断开视频连接");
                    input.extend_from_slice(&tcp[..n]);
                    while let Some(msg) = rtsp::parse(&mut input)? {
                        self.rtsp.handle(&mut self.tcp, msg).await?;
                    }
                }
                result = changes.changed() => {
                    result?;
                    let cfg = *changes.borrow_and_update();
                    if cfg.port != self.config.port {
                        self.teardown().await;
                        *self = Self::connect(self.local, cfg).await?;
                        input.clear();
                        next = None;
                        demux = Demux::default();
                    } else if cfg.size() != self.config.size() {
                        self.config = cfg;
                        next = None;
                        demux = Demux::default();
                        self.rtsp.keyframe(&mut self.tcp).await?;
                    }
                }
                datagram = self.rtcp.recv_from(&mut report) => {
                    let (n, src) = datagram?;
                    if src.ip() == self.config.phone_ip && n >= 4 && report[1] == 200 {
                        // Empty receiver report (no reception statistics).
                        self.rtcp.send_to(&[0x80, 201, 0, 1, 0x58, 0x43, 0x4c, 0x42], src).await?;
                    }
                }
                datagram = self.rtp.recv_from(&mut packet) => {
                    let (n, src) = datagram?;
                    if src.ip() != self.config.phone_ip { continue; }
                    let Some((seq, payload)) = rtp_payload(&packet[..n]) else { continue };
                    let ssrc = u32::from_be_bytes(packet[8..12].try_into()?);
                    if let Some((source, expected)) = next && source == ssrc {
                        let gap = seq.wrapping_sub(expected);
                        if gap >= 0x8000 { continue; } // duplicate or late packet
                        if gap > 0 {
                            demux.discontinuity();
                            if Instant::now() >= recover_after {
                                self.rtsp.keyframe(&mut self.tcp).await?;
                                recover_after = Instant::now() + Duration::from_millis(600);
                            }
                        }
                    }
                    next = Some((ssrc, seq.wrapping_add(1)));
                    if let Some(chunk) = demux.feed(payload, self.config.size()) {
                        video.send(chunk).await.context("视频接收端已关闭")?;
                    }
                }
            }
        }
    }
}

fn rtp_payload(packet: &[u8]) -> Option<(u16, &[u8])> {
    if packet.len() < 12 || packet[0] >> 6 != 2 {
        return None;
    }
    let seq = u16::from_be_bytes([packet[2], packet[3]]);
    let mut start = 12 + 4 * (packet[0] & 15) as usize;
    if packet[0] & 16 != 0 {
        let ext = packet.get(start..start + 4)?;
        start += 4 + 4 * u16::from_be_bytes([ext[2], ext[3]]) as usize;
    }
    let end = if packet[0] & 32 != 0 {
        packet.len().checked_sub(*packet.last()? as usize)?
    } else {
        packet.len()
    };
    let payload = packet.get(start..end)?;
    (payload.first() == Some(&0x47) && payload.len().is_multiple_of(188)).then_some((seq, payload))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mirror::VideoCodec;
    use tokio::{io::AsyncWriteExt, net::TcpListener};

    fn ts(stream_id: u8, data: &[u8]) -> Vec<u8> {
        let mut packet = vec![0x47, 0x41, stream_id, 0x30, (174 - data.len()) as u8];
        packet.resize(179 - data.len(), 0);
        packet.extend([0, 0, 1, stream_id, 0, 0, 0x80, 0, 0]);
        packet.extend(data);
        packet
    }

    #[test]
    fn rtp_extension_csrc_padding_and_pes_filtering() {
        let mut packet = vec![0xb1, 33, 0xff, 0xff];
        packet.resize(20, 0);
        packet[19] = 1;
        packet.extend([1, 2, 3, 4]);
        packet.extend(ts(0xc0, &[0, 0, 1, 0x67, 1]));
        packet.extend(ts(0xe0, &[0, 0, 0, 1, 0x40, 1, 2]));
        packet.extend([0, 2]);
        let (seq, payload) = rtp_payload(&packet).unwrap();
        assert_eq!(seq, u16::MAX);
        let chunk = Demux::default().feed(payload, (100, 200)).unwrap();
        assert_eq!(chunk.codec, VideoCodec::Hevc);
        assert_eq!(chunk.data, [0, 0, 0, 1, 0x40, 1, 2]);
        assert!(rtp_payload(&packet[..22]).is_none());
        assert!(
            rtsp::parse(&mut b"OPTIONS * RTSP/1.0\r\nContent-Length: 99999999\r\n\r\n".to_vec())
                .is_err()
        );
    }

    async fn expect(socket: &mut TcpStream, expected: &str) {
        let mut buf = vec![0; expected.len()];
        socket.read_exact(&mut buf).await.unwrap();
        assert_eq!(String::from_utf8(buf).unwrap(), expected);
    }

    #[tokio::test]
    async fn loopback_phone_negotiates_receives_idr_and_rotates() {
        timeout(Duration::from_secs(4), async {
            let local = Ipv4Addr::LOCALHOST;
            let listener = TcpListener::bind((local,0)).await.unwrap();
            let mut cfg = ScreenConfiguration::pending(local);
            cfg.port = listener.local_addr().unwrap().port();
            cfg.width = 720;
            cfg.height = 1280;
            let mut wfd = Wfd::connect(local, cfg).await.unwrap();
            let addr = wfd.rtp.local_addr().unwrap();
            let port = addr.port();
            assert_eq!(port % 2, 0);
            assert_eq!(wfd.rtcp.local_addr().unwrap().port(), port+1);
            let (tx,rx) = watch::channel(cfg);
            let (video,mut frames) = mpsc::channel(1);
            let (stop, stopped) = tokio::sync::oneshot::channel();
            let task = tokio::spawn(async move {
                tokio::select! {
                    _ = stopped => {}
                    result = wfd.run(rx, video) => panic!("unexpected WFD end {result:?}"),
                }
                wfd.teardown().await;
            });
            let (mut phone,_) = listener.accept().await.unwrap();
            phone.write_all(b"OPTIONS * RTSP/1.0\r\nCSeq: 1\r\n").await.unwrap();
            phone.write_all(b"\r\nRTSP/1.0 200 OK\r\nCSeq: 1\r\n\r\n").await.unwrap();
            expect(&mut phone, "RTSP/1.0 200 OK\r\nCSeq: 1\r\nPublic: org.wfa.wfd1.0, OPTIONS, GET_PARAMETER, SET_PARAMETER\r\nContent-Length: 0\r\n\r\nOPTIONS * RTSP/1.0\r\nCSeq: 1\r\nRequire: org.wfa.wfd1.0\r\nContent-Length: 0\r\n\r\n").await;
            let query = "wfd_client_rtp_ports\r\n";
            let setup = "wfd_presentation_URL: rtsp://phone/desktop none\r\nwfd_trigger_method: SETUP\r\n";
            phone.write_all(format!("GET_PARAMETER * RTSP/1.0\r\nCSeq: 2\r\nContent-Length: {}\r\n\r\n{query}SET_PARAMETER * RTSP/1.0\r\nCSeq: 3\r\nContent-Length: {}\r\n\r\n{setup}", query.len(), setup.len()).as_bytes()).await.unwrap();
            let caps = format!("wfd_client_rtp_ports: RTP/AVP/UDP;unicast {port} 0 mode=play\r\n");
            expect(&mut phone, &format!("RTSP/1.0 200 OK\r\nCSeq: 2\r\nContent-Type: text/parameters\r\nContent-Length: {}\r\n\r\n{caps}RTSP/1.0 200 OK\r\nCSeq: 3\r\nContent-Length: 0\r\n\r\nSETUP rtsp://phone/desktop RTSP/1.0\r\nCSeq: 2\r\nTransport: RTP/AVP/UDP;unicast;client_port={port}-{}\r\nContent-Length: 0\r\n\r\n", caps.len(),port+1)).await;
            phone.write_all(b"RTSP/1.0 200 OK\r\nCSeq: 2\r\nSession: 99;timeout=30\r\n\r\n").await.unwrap();
            expect(&mut phone,"PLAY rtsp://phone/desktop RTSP/1.0\r\nCSeq: 3\r\nSession: 99\r\nContent-Length: 0\r\n\r\n").await;
            phone.write_all(b"RTSP/1.0 200 OK\r\nCSeq: 3\r\n\r\n").await.unwrap();
            let udp = UdpSocket::bind((local,0)).await.unwrap();
            for i in 0..2 {
                if i == 1 { cfg.landscape = true; tx.send_replace(cfg); }
                expect(&mut phone,&format!("SET_PARAMETER rtsp://phone/desktop RTSP/1.0\r\nCSeq: {}\r\nSession: 99\r\nContent-Type: text/parameters\r\nContent-Length: 17\r\n\r\nwfd_idr_request\r\n",4+i)).await;
                let mut packet = vec![0x80,33,0,i,0,0,0,0,0,0,0,1];
                packet.extend(ts(0xe0,&[0,0,1,0x67,0x42]));
                udp.send_to(&packet, addr).await.unwrap();
                let frame = frames.recv().await.unwrap();
                assert_eq!(frame.codec, VideoCodec::H264);
                assert_eq!(frame.size,cfg.size());
                assert_eq!(frame.data,[0,0,1,0x67,0x42]);
            }
            stop.send(()).unwrap();
            expect(&mut phone,"TEARDOWN rtsp://phone/desktop RTSP/1.0\r\nCSeq: 6\r\nSession: 99\r\nContent-Length: 0\r\n\r\n").await;
            task.await.unwrap();
        }).await.unwrap();
    }
}
