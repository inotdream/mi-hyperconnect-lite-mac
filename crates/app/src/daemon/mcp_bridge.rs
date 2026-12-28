//! Resolve a target against live sessions on the daemon loop. Never reconnect,
//! wait for phone confirmation or perform blocking I/O on that loop.
use super::{
    BLE_SEND_ERROR, ConnectedPeer, MAX_CONCURRENT_SENDS, MAX_FILES, PeerKey, SendCancelGuard,
    SharedClipboardState, lock_unpoisoned,
};
use crate::mcp::{self, McpDaemonRequest, Reply, Tool};
use anyhow::{Context, Result, bail, ensure};
use mi_core::{
    AppConfig, LinkKind, Session, clipboard::ClipboardState, discovery::DeviceEndpoint,
    mishare::MiShare,
};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    net::SocketAddrV4,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};
use tokio::task::AbortHandle;

pub(super) struct Bridge<'a> {
    pub sessions: &'a mut BTreeMap<PeerKey, ConnectedPeer>,
    pub discovered: &'a BTreeMap<String, DeviceEndpoint>,
    pub clipboard: &'a SharedClipboardState,
    pub cfg: &'a Arc<Mutex<AppConfig>>,
    pub epoch: &'a Arc<AtomicU64>,
    pub active_sends: &'a mut Vec<AbortHandle>,
}

fn address((ip, port): PeerKey) -> SocketAddrV4 {
    SocketAddrV4::new(ip, port)
}

fn select_peer(peer: Option<SocketAddrV4>, live: &BTreeMap<PeerKey, LinkKind>) -> Result<PeerKey> {
    if live.is_empty() {
        bail!("当前没有已连接的手机，请先在 Mi HyperConnect Lite 中连接设备");
    }
    if let Some(addr) = peer {
        let key = (*addr.ip(), addr.port());
        ensure!(
            live.contains_key(&key),
            "设备 {addr} 未连接，请用 list_devices 查看已连接设备"
        );
        return Ok(key);
    }
    if live.len() == 1 {
        return Ok(*live.first_key_value().unwrap().0);
    }
    let peers: Vec<_> = live.keys().map(|&k| address(k).to_string()).collect();
    bail!("多台设备已连接，请指定 peer：{}", peers.join("、"))
}

fn describe(ep: &DeviceEndpoint, kind: Option<LinkKind>, clipboard_ready: bool) -> Value {
    json!({
        "name":ep.name, "ip":ep.ip, "port":ep.port, "peer":address((ep.ip,ep.port)),
        "connected":kind.is_some(), "link_kind":kind.map_or("disconnected", LinkKind::as_str),
        "mirror_capable":matches!(kind,Some(LinkKind::Lan | LinkKind::Direct)),
        "clipboard_capable":kind.is_some() && clipboard_ready,
    })
}

impl Bridge<'_> {
    pub(super) fn dispatch(self, req: McpDaemonRequest, mut reply: Reply) {
        if reply.is_closed() {
            return;
        }
        let live: BTreeMap<_, _> = self
            .sessions
            .iter()
            .filter(|(_, p)| !p.session.is_closed())
            .filter_map(|(&k, p)| Some((k, p.session.link_kind()?)))
            .collect();
        match req.tool {
            Tool::ListDevices {} => {
                // A session can outlast its mDNS record. The live endpoint wins.
                let mut devices: BTreeMap<_, _> = self
                    .discovered
                    .values()
                    .map(|d| ((d.ip, d.port), d))
                    .collect();
                devices.extend(self.sessions.iter().map(|(&key, p)| (key, &p.endpoint)));
                let enabled = lock_unpoisoned(self.cfg).clipboard_sync_enabled;
                let clips = lock_unpoisoned(&self.clipboard.peers);
                let list = devices
                    .into_iter()
                    .map(|(key, ep)| {
                        let ready = enabled
                            && clips
                                .get(&key)
                                .is_some_and(|(_, _, cb)| cb.state() == ClipboardState::Running);
                        describe(ep, live.get(&key).copied(), ready)
                    })
                    .collect();
                let _ = reply.send(Ok(mcp::text(Value::Array(list))));
            }
            Tool::PhoneSetClipboard { text } => {
                let state = self.clipboard.clone();
                let cfg = self.cfg.clone();
                let epoch = self.epoch.clone();
                let expected = epoch.load(Ordering::Acquire);
                tokio::spawn(async move {
                    // Do not cancel halfway through updating the OS clipboard
                    // and its watcher baseline, even if the client exits.
                    let result = publish_text(text, state, cfg, epoch, expected, live).await;
                    let _ = reply.send(result);
                });
            }
            tool => {
                let key = match select_peer(req.peer, &live) {
                    Ok(key) => key,
                    Err(e) => {
                        let _ = reply.send(Err(e));
                        return;
                    }
                };
                let p = self
                    .sessions
                    .get_mut(&key)
                    .expect("live session on daemon loop");
                if let Tool::PhoneSendFile { paths } = tool {
                    self.active_sends.retain(|h| !h.is_finished());
                    if live[&key] == LinkKind::Ble {
                        let _ = reply.send(Err(anyhow::anyhow!(BLE_SEND_ERROR)));
                    } else if self.active_sends.len() >= MAX_CONCURRENT_SENDS {
                        let _ = reply.send(Err(anyhow::anyhow!("当前并行发送任务已达上限")));
                    } else {
                        let session = p.session.clone();
                        let name = lock_unpoisoned(self.cfg).device_name.clone();
                        let task = tokio::spawn(async move {
                            tokio::select! {
                                _ = reply.closed() => {}
                                result = send_files(session, name, paths, key) => { let _ = reply.send(result); }
                            }
                        });
                        self.active_sends.push(task.abort_handle());
                    }
                } else {
                    p.headless.submit(&p.session, &p.endpoint, tool, reply);
                }
            }
        }
    }
}

async fn send_files(
    session: Session,
    name: String,
    paths: Vec<PathBuf>,
    key: PeerKey,
) -> Result<Value> {
    // Unlike a GUI drop, an explicit tool call must not silently recurse into a
    // directory or report success after skipping part of the requested batch.
    let files = tokio::task::spawn_blocking(move || -> Result<_> {
        ensure!(
            (1..=MAX_FILES).contains(&paths.len()),
            "请选择 1 至 {MAX_FILES} 个文件"
        );
        for path in &paths {
            ensure!(
                path.is_absolute() && path.symlink_metadata().is_ok_and(|m| m.is_file()),
                "不是可发送的本机常规文件：{}",
                path.display()
            );
        }
        Ok(paths)
    })
    .await??;
    ensure!(!session.is_closed(), "手机已断开连接");
    let guard = SendCancelGuard {
        task: MiShare::new(session, name).send_files(files),
        owned_session: None,
    };
    let summary = guard.task.wait().await?;
    Ok(mcp::text(
        json!({"peer":address(key),"files":summary.files.len(),"bytes":summary.bytes}),
    ))
}

async fn publish_text(
    text: String,
    state: SharedClipboardState,
    cfg: Arc<Mutex<AppConfig>>,
    epoch: Arc<AtomicU64>,
    expected: u64,
    live: BTreeMap<PeerKey, LinkKind>,
) -> Result<Value> {
    ensure!(!text.is_empty(), "剪贴板文字不能为空");
    ensure!(!live.is_empty(), "当前没有已连接的手机");
    let _gate = state.outbound_gate.lock().await;
    let enabled = move || {
        epoch.load(Ordering::Acquire) == expected && lock_unpoisoned(&cfg).clipboard_sync_enabled
    };
    ensure!(enabled(), "请先开启跨设备剪贴板同步");
    let targets: Vec<_> = lock_unpoisoned(&state.peers)
        .iter()
        .filter(|(key, (_, _, cb))| live.contains_key(key) && cb.state() == ClipboardState::Running)
        .map(|(&k, (generation, _, cb))| (k, *generation, cb.clone()))
        .collect();
    ensure!(
        !targets.is_empty(),
        "剪贴板通道未就绪，请确认手机已开启跨设备剪贴板"
    );
    let check = enabled.clone();
    let text = tokio::task::spawn_blocking(move || -> Result<_> {
        ensure!(check(), "账号已切换或剪贴板同步已关闭");
        arboard::Clipboard::new()
            .context("无法打开 Mac 剪贴板")?
            .set_text(text.as_str())
            .context("写入 Mac 剪贴板失败")?;
        Ok(text)
    })
    .await??;
    ensure!(enabled(), "账号已切换或剪贴板同步已关闭");
    *lock_unpoisoned(&state.last_text) = text.clone();
    let mut sent = Vec::new();
    let mut failed = Vec::new();
    for (key, generation, cb) in targets {
        let current = lock_unpoisoned(&state.peers)
            .get(&key)
            .is_some_and(|p| p.0 == generation);
        if current
            && enabled()
            && matches!(
                tokio::time::timeout(Duration::from_secs(5), cb.send_text(&text)).await,
                Ok(Ok(()))
            )
        {
            sent.push(address(key));
        } else {
            failed.push(address(key));
        }
    }
    ensure!(
        failed.is_empty(),
        "已写入 Mac 剪贴板，以下设备同步失败：{failed:?}"
    );
    Ok(mcp::text(json!({"synced":sent})))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;

    #[tokio::test]
    async fn discovery_is_deduplicated_but_never_used_as_a_live_session() {
        let ep = DeviceEndpoint::new(Ipv4Addr::LOCALHOST, Ipv4Addr::LOCALHOST, 43);
        let devices = BTreeMap::from([("a".into(), ep.clone()), ("b".into(), ep)]);
        let cfg = Arc::new(Mutex::new(crate::daemon::test_config()));
        let clipboard = SharedClipboardState::new(PathBuf::new());
        for tool in [
            Tool::ListDevices {},
            Tool::PhoneNav {
                key: mcp::Key::Home,
            },
        ] {
            let listing = matches!(tool, Tool::ListDevices {});
            let (reply, rx) = tokio::sync::oneshot::channel();
            Bridge {
                sessions: &mut BTreeMap::new(),
                discovered: &devices,
                clipboard: &clipboard,
                cfg: &cfg,
                epoch: &Arc::new(AtomicU64::new(1)),
                active_sends: &mut Vec::new(),
            }
            .dispatch(McpDaemonRequest { peer: None, tool }, reply);
            let result = rx.await.unwrap();
            if listing {
                let output = result.unwrap();
                let list: Value =
                    serde_json::from_str(output["content"][0]["text"].as_str().unwrap()).unwrap();
                assert_eq!(list.as_array().unwrap().len(), 1);
                assert_eq!(list[0]["link_kind"], "disconnected");
            } else {
                assert!(result.unwrap_err().to_string().contains("没有已连接的手机"));
            }
        }
    }

    #[test]
    fn auto_selection_never_guesses_between_live_peers() {
        let mut live = BTreeMap::new();
        let a = (Ipv4Addr::LOCALHOST, 43);
        let b = (Ipv4Addr::LOCALHOST, 44);
        assert!(select_peer(None, &live).is_err());
        live.insert(a, LinkKind::Ble);
        assert_eq!(select_peer(None, &live).unwrap(), a);
        assert!(select_peer(Some(address(b)), &live).is_err());
        live.insert(b, LinkKind::Direct);
        let error = select_peer(None, &live).unwrap_err().to_string();
        assert!(
            error.contains("peer")
                && error.contains("127.0.0.1:43")
                && error.contains("127.0.0.1:44")
        );
        assert_eq!(select_peer(Some(address(b)), &live).unwrap(), b);
    }

    #[test]
    fn capabilities_reflect_live_transport_and_clipboard_channel() {
        let ep = DeviceEndpoint::new(Ipv4Addr::LOCALHOST, Ipv4Addr::LOCALHOST, 43);
        for (kind, label, mirror) in [
            (None, "disconnected", false),
            (Some(LinkKind::Ble), "ble", false),
            (Some(LinkKind::Lan), "lan", true),
            (Some(LinkKind::Direct), "direct", true),
        ] {
            let device = describe(&ep, kind, true);
            assert_eq!(device["peer"], "127.0.0.1:43");
            assert_eq!(device["link_kind"], label);
            assert_eq!(device["mirror_capable"], mirror);
            assert_eq!(device["clipboard_capable"], kind.is_some());
            assert_eq!(describe(&ep, kind, false)["clipboard_capable"], false);
        }
    }
}
