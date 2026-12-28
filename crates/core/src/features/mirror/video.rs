//! WFD desktop RTP carries a transport stream, not RFC 6184/7798 NAL packets.
//! Strip TS adaptation and PES headers, preserving the Annex-B byte stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VideoCodec {
    H264,
    Hevc,
}

#[derive(Debug)]
pub struct VideoChunk {
    pub codec: VideoCodec,
    /// Logical phone canvas; the encoded picture can have a different size.
    pub size: (u32, u32),
    /// Ordered Annex-B bytes. A NAL unit may span multiple chunks.
    pub data: Vec<u8>,
}

#[derive(Default)]
pub(super) struct Demux {
    pid: Option<u16>,
    header: Vec<u8>,
    in_pes: bool,
    codec: Option<VideoCodec>,
    probe: Vec<u8>,
}

impl Demux {
    pub(super) fn discontinuity(&mut self) {
        self.pid = None;
        self.in_pes = false;
        self.header.clear();
        self.probe.clear();
    }

    pub(super) fn feed(&mut self, payload: &[u8], size: (u32, u32)) -> Option<VideoChunk> {
        let mut data = Vec::new();
        for ts in payload.as_chunks::<188>().0 {
            if ts[0] != 0x47 || ts[1] & 0x80 != 0 || ts[3] & 0xd0 != 0x10 {
                continue;
            }
            let pid = u16::from_be_bytes([ts[1] & 0x1f, ts[2]]);
            let offset = if ts[3] & 0x20 != 0 {
                5 + ts[4] as usize
            } else {
                4
            };
            let Some(mut bytes) = ts.get(offset..) else {
                continue;
            };
            if ts[1] & 0x40 != 0 {
                // A WFD desktop has one video PES, stream_id 0xE0..0xEF.
                // PAT, PMT, audio and padding have other identifiers.
                if !matches!(bytes, [0, 0, 1, 0xe0..=0xef, ..]) {
                    continue;
                }
                self.pid = Some(pid);
                self.in_pes = false;
                self.header.clear();
            }
            if self.pid != Some(pid) {
                continue;
            }
            if !self.in_pes {
                // The optional PES header (PTS, DTS, stuffing) can cross a TS boundary.
                while !bytes.is_empty() && !self.in_pes {
                    let n = if self.header.len() < 9 {
                        9
                    } else {
                        9 + self.header[8] as usize
                    };
                    let take = bytes.len().min(n - self.header.len());
                    self.header.extend_from_slice(&bytes[..take]);
                    bytes = &bytes[take..];
                    self.in_pes =
                        self.header.len() >= 9 && self.header.len() == 9 + self.header[8] as usize;
                }
            }
            data.extend_from_slice(bytes);
        }
        if data.is_empty() {
            return None;
        }
        if self.codec.is_none() {
            self.probe.extend_from_slice(&data);
            let Some((i, codec)) = parameter_set(&self.probe) else {
                // Retain only a possible split start code and NAL header.
                let keep = self.probe.len().saturating_sub(5);
                self.probe.drain(..keep);
                return None;
            };
            self.codec = Some(codec);
            data = self.probe.split_off(i);
            self.probe.clear();
        }
        Some(VideoChunk {
            codec: self.codec?,
            size,
            data,
        })
    }
}

fn parameter_set(data: &[u8]) -> Option<(usize, VideoCodec)> {
    data.windows(5).enumerate().find_map(|(i, w)| {
        if w[..3] != [0, 0, 1] {
            return None;
        }
        let codec = match w[3] {
            b if b & 0x1f == 7 => VideoCodec::H264,           // SPS
            0x40 | 0x42 if w[4] & 7 != 0 => VideoCodec::Hevc, // VPS or SPS
            _ => return None,
        };
        let start = if i > 0 && data[i - 1] == 0 { i - 1 } else { i };
        Some((start, codec))
    })
}
