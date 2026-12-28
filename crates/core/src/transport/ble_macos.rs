//! macOS CoreBluetooth (BLE) discovery and GATT link for finding personal-hotspot host phones.
//!
//! When a Xiaomi phone hosts a Personal Wi-Fi Hotspot (SoftAP), HyperOS does not advertise
//! `_lyra-mdns._udp.local.` on the hotspot interface, and its Lyra KCP UDP port is ephemeral.
//! This module scans nearby Xiaomi Lyra BLE advertisements (`0xFCC0` / `0xFC66`) matching the
//! active Xiaomi account, performs a brief BLE GATT handshake to obtain the phone's live LAN
//! UDP/KCP port (`peer_lan_port`), and returns a standard [`DeviceEndpoint`] pointing at the
//! hotspot default gateway so the daemon can connect over full-speed LAN.

#[cfg(target_os = "macos")]
mod imp {
    use crate::{
        Result,
        discovery::DeviceEndpoint,
        identity::Account,
        session::{ConnectOptions, Session},
        transport::link::{BoxFuture, Link, LinkCapabilities, LinkId, LinkKind, MEDIUM_BLE},
    };
    use anyhow::{Context, bail, ensure};
    use btleplug::api::{
        Central, CharPropFlags, Characteristic, Manager as _, Peripheral as _, ScanFilter,
        WriteType,
    };
    use btleplug::platform::{Adapter, Manager, Peripheral};
    use futures::StreamExt;
    use sha2::{Digest, Sha256};
    use std::{
        collections::VecDeque,
        net::Ipv4Addr,
        sync::{
            Arc, Mutex,
            atomic::{AtomicBool, Ordering},
        },
        time::{Duration, Instant},
    };
    use tokio::sync::{mpsc, oneshot};
    use uuid::Uuid;

    const UUID_FCC0: Uuid = Uuid::from_u128(0x0000_fcc0_0000_1000_8000_0080_5f9b_34fb);
    const UUID_FC66: Uuid = Uuid::from_u128(0x0000_fc66_0000_1000_8000_0080_5f9b_34fb);
    const UUID_LYRA_SERVICE_ALT: Uuid =
        Uuid::from_u128(0x0000_fcc0_36a2_11ea_8467_484d_7e99_a198);
    const UUID_LYRA_WRITE: Uuid = Uuid::from_u128(0x0000_0001_09da_4bed_9652_f507_366f_cfc5);
    const UUID_LYRA_NOTIFY: Uuid = Uuid::from_u128(0x0000_0002_09da_4bed_9652_f507_366f_cfc5);

    /// Conservative BLE ATT payload chunk size (fits comfortably within standard BLE 4.2+/5.x MTU).
    const BLE_MAX_PACKET: usize = 180;

    fn pack_ble(payload: &[u8], index: u16, max_packet: usize) -> Result<Vec<Vec<u8>>> {
        ensure!(
            max_packet > 8 && max_packet <= 4095,
            "unsupported BLE packet size"
        );
        let size = max_packet - 8;
        let count = payload.len().div_ceil(size).max(1);
        let mut packets = Vec::with_capacity(count);
        for sequence in 0..count {
            let start = sequence * size;
            let end = (start + size).min(payload.len());
            let length = 8 + end - start;
            let mut packet = vec![
                0x55,
                0xaa,
                (length >> 4) as u8,
                ((length << 4) as u8) | 8,
                (index >> 8) as u8,
                index as u8,
                sequence as u8,
                if sequence == 0 { 0x80 } else { 0 }
                    | if sequence + 1 == count { 0x40 } else { 0 },
            ];
            packet.extend_from_slice(&payload[start..end]);
            packets.push(packet);
        }
        Ok(packets)
    }

    #[derive(Default)]
    struct BleAssembler {
        pending: Option<(u16, u8, Vec<u8>)>,
    }

    impl BleAssembler {
        fn feed(&mut self, packet: &[u8]) -> Result<Option<Vec<u8>>> {
            ensure!(
                packet.len() >= 8 && packet[..2] == [0x55, 0xaa],
                "invalid Lyra BLE packet header"
            );
            let length = (usize::from(packet[2]) << 4) | usize::from(packet[3] >> 4);
            ensure!(length == packet.len(), "Lyra BLE packet length mismatch");
            let header_length = usize::from(packet[3] & 15);
            ensure!(
                header_length >= 8 && header_length <= length,
                "invalid Lyra BLE header length"
            );
            let flags = packet[7];
            let payload_end = if flags & 0x20 != 0 {
                ensure!(length >= 12, "Lyra BLE CRC packet is incomplete");
                let end = length - 4;
                let mut crc = flate2::Crc::new();
                crc.update(&packet[..end]);
                ensure!(
                    crc.sum() == u32::from_be_bytes(packet[end..].try_into().unwrap()),
                    "Lyra BLE CRC mismatch"
                );
                end
            } else {
                length
            };
            ensure!(
                header_length <= payload_end,
                "invalid Lyra BLE header/CRC overlap"
            );
            if flags & 3 == 1 {
                tracing::debug!("[ble-macos] transport control packet received");
                return Ok(None);
            }
            ensure!(flags & 3 == 0, "unsupported Lyra BLE packet kind");
            let index = u16::from_be_bytes([packet[4], packet[5]]);
            let sequence = packet[6];
            if flags & 0x80 != 0 {
                self.pending = Some((index, sequence, packet[header_length..payload_end].to_vec()));
            } else {
                let (prev_idx, prev_seq, data) = self
                    .pending
                    .as_mut()
                    .context("Lyra BLE continuation without first fragment")?;
                ensure!(
                    *prev_idx == index && prev_seq.wrapping_add(1) == sequence,
                    "Lyra BLE fragment sequence mismatch"
                );
                data.extend_from_slice(&packet[header_length..payload_end]);
                *prev_seq = sequence;
            }
            if flags & 0x40 != 0 {
                Ok(self.pending.take().map(|(_, _, data)| data))
            } else {
                Ok(None)
            }
        }
    }

    #[derive(Clone, Debug)]
    struct LyraAdvertisement {
        device_type: u8,
        same_account: Option<bool>,
        name: Option<String>,
    }

    fn decode_truncated_utf8(raw: &[u8]) -> Option<String> {
        for end in (1..=raw.len()).rev() {
            if let Ok(s) = std::str::from_utf8(&raw[..end]) {
                let t = s.trim_matches('\0').trim();
                if !t.is_empty() {
                    return Some(t.to_string());
                }
            }
        }
        None
    }

    fn parse_lyra_advertisement(data: &[u8], account_filter: [u8; 2]) -> Option<LyraAdvertisement> {
        if data.len() < 7 {
            return None;
        }
        let flags = u16::from_be_bytes([data[0], data[1]]);
        let mut pos = 7;
        let same_account = if flags & 1 != 0 {
            if data.len() < pos + 2 {
                return None;
            }
            let same = data[pos..pos + 2] == account_filter;
            pos += 2;
            Some(same)
        } else {
            None
        };
        for (flag, len) in [(2, 2), (4, 3)] {
            if flags & flag != 0 {
                pos += len;
            }
        }
        if pos > data.len() {
            return None;
        }
        let mut name = None;
        while pos < data.len() {
            let head = data[pos];
            pos += 1;
            let (kind, length) = if head < 0xa0 {
                (head >> 4, usize::from(head & 15))
            } else {
                let length = *data.get(pos)?;
                pos += 1;
                (
                    head,
                    usize::from(if flags & 0x100 != 0 {
                        length
                    } else {
                        length >> 4
                    }),
                )
            };
            let value = data.get(pos..pos + length)?;
            if kind == 2 {
                name = decode_truncated_utf8(value);
            }
            pos += length;
        }
        Some(LyraAdvertisement {
            device_type: data[2],
            same_account,
            name,
        })
    }

    struct WriteJob {
        payload: Vec<u8>,
        reply: oneshot::Sender<Result<()>>,
    }

    struct MacBleLink {
        id: LinkId,
        writes: mpsc::Sender<WriteJob>,
        incoming: tokio::sync::Mutex<mpsc::UnboundedReceiver<Result<Vec<u8>>>>,
        pending: Mutex<VecDeque<Vec<u8>>>,
        last_received: Mutex<Instant>,
        closed: Arc<AtomicBool>,
        peripheral: Peripheral,
        // Keep CoreBluetooth manager & adapter alive for the entire BLE link lifetime;
        // dropping them terminates btleplug's macOS event loop immediately.
        _central: Adapter,
        _manager: Manager,
    }

    impl MacBleLink {
        async fn connect(
            manager: Manager,
            central: Adapter,
            peripheral: Peripheral,
            label: &str,
        ) -> Result<Self> {
            if !peripheral.is_connected().await.unwrap_or(false) {
                tokio::time::timeout(Duration::from_secs(6), peripheral.connect())
                    .await
                    .context("CoreBluetooth connect timed out")?
                    .context("CoreBluetooth connect failed")?;
            }
            tokio::time::timeout(Duration::from_secs(6), peripheral.discover_services())
                .await
                .context("CoreBluetooth discover_services timed out")?
                .context("CoreBluetooth discover_services failed")?;

            let chars = peripheral.characteristics();
            let write_char: Characteristic = chars
                .iter()
                .find(|c| c.uuid == UUID_LYRA_WRITE)
                .cloned()
                .context("Lyra BLE write characteristic (00000001-09da-...) not found")?;
            let notify_char: Characteristic = chars
                .iter()
                .find(|c| c.uuid == UUID_LYRA_NOTIFY)
                .cloned()
                .context("Lyra BLE notify characteristic (00000002-09da-...) not found")?;

            // Open notification stream BEFORE subscribing so no early frames are missed.
            let mut stream = peripheral
                .notifications()
                .await
                .context("failed to open BLE notification stream")?;

            tokio::time::timeout(Duration::from_secs(5), peripheral.subscribe(&notify_char))
                .await
                .context("CoreBluetooth subscribe timed out")?
                .context("CoreBluetooth subscribe failed")?;

            // Match HyperClix: prefer ATT Write Request (WithResponse) when supported.
            let write_type = if write_char.properties.contains(CharPropFlags::WRITE) {
                WriteType::WithResponse
            } else {
                WriteType::WithoutResponse
            };
            tracing::info!(
                "[ble-macos] GATT ready for {label:?}: write_props={:?} mode={write_type:?}",
                write_char.properties
            );

            let closed = Arc::new(AtomicBool::new(false));
            let (in_tx, in_rx) = mpsc::unbounded_channel::<Result<Vec<u8>>>();
            let (wr_tx, mut wr_rx) = mpsc::channel::<WriteJob>(32);

            // Notification reader task
            let closed_rx = closed.clone();
            let notify_uuid = notify_char.uuid;
            tokio::spawn(async move {
                let mut assembler = BleAssembler::default();
                while let Some(ev) = stream.next().await {
                    if closed_rx.load(Ordering::Acquire) {
                        break;
                    }
                    if ev.uuid != notify_uuid {
                        continue;
                    }
                    tracing::debug!("[ble-macos] rx {} bytes", ev.value.len());
                    match assembler.feed(&ev.value) {
                        Ok(Some(msg)) => {
                            if in_tx.send(Ok(msg)).is_err() {
                                break;
                            }
                        }
                        Ok(None) => {}
                        Err(err) => {
                            tracing::warn!("[ble-macos] reassembly error: {err:#}");
                            let _ = in_tx.send(Err(err));
                            break;
                        }
                    }
                }
            });

            // Writer task
            let p_tx = peripheral.clone();
            let closed_tx = closed.clone();
            tokio::spawn(async move {
                let mut frame_index: u16 = u16::MAX;
                while let Some(job) = wr_rx.recv().await {
                    if closed_tx.load(Ordering::Acquire) {
                        let _ = job.reply.send(Err(anyhow::anyhow!("BLE link closed")));
                        break;
                    }
                    frame_index = frame_index.wrapping_add(1);
                    let res = async {
                        let packets = pack_ble(&job.payload, frame_index, BLE_MAX_PACKET)?;
                        for pkt in packets {
                            p_tx.write(&write_char, &pkt, write_type)
                                .await
                                .context("CoreBluetooth characteristic write failed")?;
                        }
                        Ok(())
                    }
                    .await;
                    let _ = job.reply.send(res);
                }
            });

            Ok(Self {
                id: LinkId::new(LinkKind::Ble, label),
                writes: wr_tx,
                incoming: tokio::sync::Mutex::new(in_rx),
                pending: Mutex::new(VecDeque::new()),
                last_received: Mutex::new(Instant::now()),
                closed,
                peripheral,
                _central: central,
                _manager: manager,
            })
        }
    }

    impl Link for MacBleLink {
        fn id(&self) -> LinkId {
            self.id.clone()
        }
        fn kind(&self) -> LinkKind {
            LinkKind::Ble
        }
        fn capabilities(&self) -> LinkCapabilities {
            LinkCapabilities {
                mediums: MEDIUM_BLE,
                max_payload: 65535,
                rtt: Some(Duration::from_millis(60)),
            }
        }
        fn medium(&self) -> u64 {
            MEDIUM_BLE
        }
        fn is_active(&self) -> bool {
            !self.closed.load(Ordering::Acquire)
        }
        fn last_received(&self) -> Option<Instant> {
            Some(*self.last_received.lock().unwrap_or_else(|e| e.into_inner()))
        }
        fn queue(&self, message: &[u8]) -> Result<()> {
            ensure!(
                !self.closed.load(Ordering::Acquire),
                "BLE physical link has been retired"
            );
            self.pending
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push_back(message.to_vec());
            Ok(())
        }
        fn flush(&self) -> BoxFuture<'_, Result<()>> {
            Box::pin(async move {
                loop {
                    let message = {
                        let pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
                        match pending.front() {
                            Some(m) => m.clone(),
                            None => break,
                        }
                    };
                    let (tx, rx) = oneshot::channel();
                    self.writes
                        .send(WriteJob {
                            payload: message,
                            reply: tx,
                        })
                        .await
                        .map_err(|_| anyhow::anyhow!("BLE writer stopped"))?;
                    rx.await
                        .map_err(|_| anyhow::anyhow!("BLE writer dropped reply"))??;
                    self.pending
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .pop_front();
                }
                Ok(())
            })
        }
        fn recv(&mut self) -> BoxFuture<'_, Result<Vec<u8>>> {
            Box::pin(async move {
                let mut rx = self.incoming.lock().await;
                let msg = rx
                    .recv()
                    .await
                    .ok_or_else(|| anyhow::anyhow!("BLE notification stream ended"))??;
                *self.last_received.lock().unwrap_or_else(|e| e.into_inner()) = Instant::now();
                Ok(msg)
            })
        }
        fn close(&self) -> BoxFuture<'_, Result<()>> {
            Box::pin(async move {
                self.closed.store(true, Ordering::Release);
                let _ = tokio::time::timeout(Duration::from_secs(2), self.peripheral.disconnect())
                    .await;
                Ok(())
            })
        }
    }

    fn ble_fallback_ip(name: &str) -> Ipv4Addr {
        let h = Sha256::digest(name.as_bytes());
        Ipv4Addr::new(169, 254, 200 + (h[0] % 50), 1 + (h[1] % 250))
    }

    /// Scans nearby Xiaomi Lyra BLE peripherals on macOS CoreBluetooth, establishes a BLE
    /// session, probes the phone's LAN or hotspot gateway endpoint while BLE is alive when a
    /// local LAN IP is available, and returns either the upgraded LAN `Session` or the live BLE
    /// `Session` fallback so nearby same-account phones work even across different networks
    /// (e.g., phone on 5G, Mac on Wi-Fi/VPN) for clipboard sync and P2P handoffs.
    #[allow(clippy::too_many_arguments)]
    pub async fn connect_hotspot_via_ble(
        account: &Account,
        device_name: &str,
        local_ip: Option<Ipv4Addr>,
        gateway_ip: Option<Ipv4Addr>,
        skip_names: &[String],
        scan_duration: Duration,
        lan_wifi_caps: Option<crate::WifiCapabilities>,
        lan_p2p_mac: Option<String>,
        prefer_p2p_upgrade: bool,
    ) -> Result<Option<(DeviceEndpoint, Session)>> {
        let manager = Manager::new()
            .await
            .context("init macOS CoreBluetooth manager")?;
        let adapters = manager
            .adapters()
            .await
            .context("enumerate macOS Bluetooth adapters")?;
        let Some(central) = adapters.into_iter().next() else {
            bail!("no Bluetooth adapter available on macOS");
        };

        central
            .start_scan(ScanFilter::default())
            .await
            .context("start CoreBluetooth LE scan")?;
        tokio::time::sleep(scan_duration).await;
        let _ = tokio::time::timeout(Duration::from_secs(2), central.stop_scan()).await;

        let account_filter: [u8; 2] = Sha256::digest(account.uid.as_bytes())[..2]
            .try_into()
            .unwrap();
        let peripherals = central
            .peripherals()
            .await
            .context("list scanned CoreBluetooth peripherals")?;
        let total_peripherals = peripherals.len();

        let mut candidates: Vec<(Peripheral, String, u32, bool)> = Vec::new();
        for p in peripherals {
            let Ok(Some(props)) = p.properties().await else {
                continue;
            };
            if !props.service_data.is_empty() || props.manufacturer_data.contains_key(&0x038F) {
                tracing::debug!(
                    "[ble-macos] seen peripheral name={:?} svc_data_keys={:?} svcs={:?} mfr_keys={:?}",
                    props.local_name,
                    props.service_data.keys().collect::<Vec<_>>(),
                    props.services,
                    props.manufacturer_data.keys().collect::<Vec<_>>(),
                );
            }
            let adv_data = props
                .service_data
                .get(&UUID_FCC0)
                .or_else(|| props.service_data.get(&UUID_FC66))
                .or_else(|| props.service_data.get(&UUID_LYRA_SERVICE_ALT));
            let parsed = adv_data.and_then(|d| parse_lyra_advertisement(d, account_filter));
            let has_lyra_svc = props
                .services
                .iter()
                .any(|u| *u == UUID_FCC0 || *u == UUID_FC66 || *u == UUID_LYRA_SERVICE_ALT);

            let (same_account, adv_name, dev_type) = match parsed {
                Some(ref a) => {
                    if a.same_account == Some(false) {
                        continue;
                    }
                    (
                        a.same_account == Some(true),
                        a.name.clone(),
                        u32::from(a.device_type),
                    )
                }
                None if has_lyra_svc => (false, None, 1),
                None => continue,
            };

            let display_name = adv_name.or(props.local_name).unwrap_or_else(|| {
                gateway_ip
                    .map(|g| format!("Xiaomi ({g})"))
                    .unwrap_or_else(|| "Xiaomi (BLE)".to_string())
            });

            // Skip phones already connected via LAN or BLE.
            if skip_names
                .iter()
                .any(|existing| !existing.is_empty() && existing.contains(&display_name))
            {
                tracing::debug!(
                    "[ble-macos] skipping already-connected peer {display_name:?}"
                );
                continue;
            }
            candidates.push((p, display_name, dev_type, same_account));
        }

        // Prefer exact same-account matches first.
        candidates.sort_by_key(|c| !c.3);
        tracing::info!(
            "[ble-macos] BLE scan saw {total_peripherals} peripheral(s), matched {} candidate(s) (local_ip={local_ip:?}, gateway={gateway_ip:?})",
            candidates.len()
        );

        let effective_local_ip = local_ip.unwrap_or(Ipv4Addr::UNSPECIFIED);

        for (peripheral, name, device_type, _same) in candidates.into_iter().take(3) {
            tracing::info!("[ble-macos] connecting to candidate {name:?} over BLE GATT");
            let ble_link = match MacBleLink::connect(
                manager.clone(),
                central.clone(),
                peripheral.clone(),
                &name,
            )
            .await
            {
                Ok(link) => link,
                Err(err) => {
                    tracing::warn!("[ble-macos] BLE connect to {name:?} failed: {err:#}");
                    let _ = tokio::time::timeout(Duration::from_secs(2), peripheral.disconnect())
                        .await;
                    continue;
                }
            };
            let synthetic_ip = gateway_ip.unwrap_or_else(|| ble_fallback_ip(&name));
            let placeholder_ep = DeviceEndpoint {
                local_ip: effective_local_ip,
                ip: synthetic_ip,
                port: 0,
                name: name.clone(),
                device_type,
                instance: format!("ble-live-{synthetic_ip}"),
            };
            let opts = ConnectOptions {
                device_name: device_name.to_string(),
                wifi_capabilities: lan_wifi_caps,
                p2p_device_address: lan_p2p_mac.clone(),
                prefer_p2p_upgrade,
                timeout: Duration::from_secs(9),
                ..Default::default()
            };
            let (ble_sess, waiting) =
                match Session::start_link(account, &placeholder_ep, opts.clone(), Box::new(ble_link))
                {
                    Ok(pair) => pair,
                    Err(err) => {
                        tracing::warn!("[ble-macos] start BLE session failed: {err:#}");
                        continue;
                    }
                };
            let ready = tokio::time::timeout(Duration::from_secs(9), waiting).await;
            if !matches!(ready, Ok(Ok(Ok(())))) {
                let _ = tokio::time::timeout(Duration::from_secs(2), ble_sess.close()).await;
                tracing::warn!("[ble-macos] BLE handshake for {name:?} did not complete: {ready:?}");
                continue;
            }

            // Prefer the phone's real LAN IP/port reported in BLE Networking (`peer_lan_info`)
            // — this works on office/home Wi-Fi even when mDNS multicast is blocked.
            // Fall back to `gateway_ip` when `peer_lan_info` has no IP (Personal Hotspot host).
            let (probe_ip, probe_port, is_real_lan) = if let Some(info) = ble_sess.peer_lan_info()
                && info.port != 0
            {
                (Some(info.ip), info.port, true)
            } else if let Some(port) = ble_sess.peer_lan_port()
                && port != 0
                && let Some(gw) = gateway_ip
            {
                (Some(gw), port, false)
            } else {
                (None, 0, false)
            };

            if let (Some(lip), Some(pip)) = (local_ip, probe_ip)
                && probe_port != 0
            {
                let lan_ep = DeviceEndpoint {
                    local_ip: lip,
                    ip: pip,
                    port: probe_port,
                    name: name.clone(),
                    device_type,
                    instance: if is_real_lan {
                        format!("ble-lan-{pip}")
                    } else {
                        format!("hotspot-{pip}")
                    },
                };
                tracing::info!(
                    "[ble-macos] probing phone LAN {pip}:{probe_port} (real_lan={is_real_lan}) for {name:?} while BLE is active"
                );
                let lan_opts = ConnectOptions {
                    timeout: Duration::from_secs(4),
                    ..opts
                };
                match tokio::time::timeout(
                    Duration::from_secs(4),
                    Session::connect(account, &lan_ep, lan_opts),
                )
                .await
                {
                    Ok(Ok(lan_sess)) => {
                        let _ = ble_sess.close().await;
                        tracing::info!(
                            "[ble-macos] phone {name:?} upgraded to LAN {pip}:{probe_port}"
                        );
                        return Ok(Some((lan_ep, lan_sess)));
                    }
                    Ok(Err(err)) => {
                        tracing::info!(
                            "[ble-macos] LAN probe {pip}:{probe_port} failed ({err:#}); keeping live BLE session"
                        );
                    }
                    Err(_) => {
                        tracing::info!(
                            "[ble-macos] LAN probe {pip}:{probe_port} timed out; keeping live BLE session"
                        );
                    }
                }
            }

            // Keep the live BLE session directly (clipboard & P2P/transfer ready even across
            // different networks such as phone on 5G and Mac on Wi-Fi/VPN!).
            let ble_ip = probe_ip.unwrap_or_else(|| ble_fallback_ip(&name));
            let ble_ep = DeviceEndpoint {
                local_ip: effective_local_ip,
                ip: ble_ip,
                port: if probe_port != 0 { probe_port } else { 1 },
                name: name.clone(),
                device_type,
                instance: format!("ble-live-{ble_ip}"),
            };
            tracing::info!(
                "[ble-macos] peer {name:?} active over live BLE (ip={ble_ip}, clipboard/P2P ready)"
            );
            return Ok(Some((ble_ep, ble_sess)));
        }
        Ok(None)
    }
}

#[cfg(target_os = "macos")]
pub use imp::connect_hotspot_via_ble;

#[cfg(not(target_os = "macos"))]
#[allow(clippy::too_many_arguments)]
pub async fn connect_hotspot_via_ble(
    _account: &crate::identity::Account,
    _device_name: &str,
    _local_ip: Option<std::net::Ipv4Addr>,
    _gateway_ip: Option<std::net::Ipv4Addr>,
    _skip_names: &[String],
    _scan_duration: std::time::Duration,
    _lan_wifi_caps: Option<crate::WifiCapabilities>,
    _lan_p2p_mac: Option<String>,
    _prefer_p2p_upgrade: bool,
) -> crate::Result<Option<(crate::discovery::DeviceEndpoint, crate::session::Session)>> {
    Ok(None)
}
