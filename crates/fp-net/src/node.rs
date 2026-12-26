//! The sharing node: listens for other computers, keeps the device list, runs
//! pairing and transfers, and reports everything as events.
//!
//! Security model, in short:
//! - Every connection is TLS 1.3 with both sides' certificates.
//! - A device ID is derived from its certificate, so it can't be spoofed.
//! - Pairing shows a code derived from the TLS session on both screens; both
//!   users must approve. Only then is the device ID stored as trusted.
//! - Transfers are accepted only from trusted device IDs, only after the
//!   receiving user approves, and only into the folder they chose. Paths in
//!   an offer are sanitised; files are written to a hidden `.fporter-part`
//!   file and renamed only after their BLAKE3 hash matches.
//! - Resume (protocol 2): only the paired device that started a transfer can
//!   continue it, by its transfer ID. The receiver hashes the partial file it
//!   kept and the sender checks that hash against its own file before
//!   continuing; the whole-file hash is still checked before the rename.

use std::collections::{HashMap, HashSet};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime};

use fp_core::dto::{
    ConflictPolicy, Device, DeviceSelf, DeviceState, InterruptReason, Os, PairingStarted,
    PickedItems, TransferDirection, TransferItemSummary, TransferStarted, TransferState,
    TransferSummary,
};
use fp_core::events::{
    self as ev, emit, DeviceEvent, DeviceLost, EventSink, PairIncoming, PairOutcome, PairResult,
    TransferConflict, TransferIncoming, TransferProgress, TransferStateChanged,
};
use fp_core::{ids, time, AppError, ErrorCode, MIN_PROTOCOL_VERSION, PROTOCOL_VERSION};
use fp_store::devices::DeviceRecord;
use fp_store::resume::{ResumeRecord, ResumeRole};
use fp_store::transfers::is_terminal;
use fp_store::Store;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt, WriteHalf};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, oneshot, Notify};
use tokio::time::timeout;
use tokio_rustls::{TlsAcceptor, TlsConnector, TlsStream};
use tokio_util::sync::CancellationToken;

use crate::awake::AwakeGuard;
use crate::discovery::{Discovery, Found};
use crate::identity::{device_id_of, fingerprint_of, Identity, IdentityError};
use crate::paths::{
    dedupe_rels, is_locked, is_transient_lock, keep_both_in, legacy_part_path, move_to_trash,
    part_path, retry_io, sanitize_rel, ExistingNames, NameLimit, RENAME_WAITS,
};
use crate::selection::Selection;
use crate::tls;
use crate::wire::{
    encoded_len, read_msg, spawn_reader, spawn_reader_with, split_offer, write_msg, FileProblem,
    Hello, Msg, Offer, Purpose, ResumePoint, WireError, WireFile, WireItem, CHUNK, MAX_FRAME,
    MAX_OFFER_BYTES, OFFER_PART_BYTES, PROTOCOL_PARTS,
};

pub const DEFAULT_PORT: u16 = 47800;
const PAIRING_TTL: Duration = Duration::from_secs(120);
const APPROVAL_TTL: Duration = Duration::from_secs(600);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
const PROGRESS_EVERY: Duration = Duration::from_millis(100);
const MAX_FILES: usize = 200_000;
/// Per address when a device has several (the next one is tried after).
const CONNECT_EACH_TIMEOUT: Duration = Duration::from_secs(2);
/// On Windows, with nothing found on the network for this long, say the
/// firewall may be in the way.
const FIREWALL_HINT_AFTER: Duration = Duration::from_secs(45);
/// A heartbeat tick this much later than due means the computer slept.
const SLEEP_GAP: Duration = Duration::from_secs(10);

/// The receiver flushes a partial file and records its length at least this
/// often, so a crash loses at most this much of it.
const CHECKPOINT_BYTES: u64 = 64 * 1024 * 1024;

type Stream = TlsStream<TcpStream>;
type Rx = mpsc::Receiver<Result<Msg, WireError>>;

/// Timings for heartbeat, resume and cleanup. Defaults match the contract;
/// tests shorten them.
#[derive(Debug, Clone)]
pub struct Tuning {
    /// How often each side pings during a transfer.
    pub heartbeat: Duration,
    /// Silence after which the connection counts as lost.
    pub silence: Duration,
    /// First wait before an automatic resume; doubles up to `backoff_max`.
    pub backoff_first: Duration,
    pub backoff_max: Duration,
    /// How long the sender keeps retrying on its own after a drop.
    pub auto_resume_for: Duration,
    /// After this long since the receiver approved, resuming asks again.
    pub reapprove_after: Duration,
    /// Partial files of an interrupted transfer are deleted after this.
    pub keep_partial_for: Duration,
}

impl Default for Tuning {
    fn default() -> Self {
        Self {
            heartbeat: Duration::from_secs(5),
            silence: Duration::from_secs(20),
            backoff_first: Duration::from_secs(1),
            backoff_max: Duration::from_secs(30),
            auto_resume_for: Duration::from_secs(10 * 60),
            reapprove_after: Duration::from_secs(24 * 3600),
            keep_partial_for: Duration::from_secs(7 * 24 * 3600),
        }
    }
}

/// Test-only faults on the sending side. Each fires once.
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fault {
    /// Cut the connection once this many file bytes went out in a session.
    DropAfterBytes(u64),
    /// Cut the connection right after this many files were sent in a session.
    DropAfterFiles(u32),
    /// After this many bytes, go silent (no data, no pings) but keep the
    /// connection open, until the other side gives up.
    StallAfterBytes(u64),
}

/// Free bytes for a destination folder (replaceable in tests).
pub type FreeSpaceFn = dyn Fn(&Path) -> Option<u64> + Send + Sync;

pub struct NodeConfig {
    /// Where the identity lives (the app data folder).
    pub data_dir: PathBuf,
    /// Where the device key is kept.
    pub key_store: crate::identity::KeyStore,
    pub store: Arc<Store>,
    pub events: Arc<dyn EventSink>,
    pub name: String,
    pub os_version: Option<String>,
    /// Preferred listening port; falls back to any free port. 0 = any.
    pub port: u16,
    /// Default save location for received files.
    pub downloads_dir: PathBuf,
    /// Advertise and browse with mDNS (off in tests).
    pub discovery: bool,
    /// Advertise this device ("Visible to nearby computers").
    pub discoverable: bool,
    /// Where Replace puts the user's existing file.
    pub trash: Trash,
}

/// Where replaced files go.
#[derive(Debug, Clone)]
pub enum Trash {
    /// The OS Trash / Recycle Bin.
    System,
    /// A plain folder (tests).
    Folder(PathBuf),
}

impl Trash {
    fn put(&self, path: &Path) -> Result<(), String> {
        match self {
            Trash::System => move_to_trash(path).map(|_| ()),
            Trash::Folder(dir) => fp_fs::trash::move_to_folder(dir, path).map(|_| ()),
        }
    }
}

#[derive(Clone)]
pub struct Node(Arc<Inner>);

struct Peer {
    name: String,
    os: Os,
    os_version: Option<String>,
    /// Where it can be reached, best first (never empty).
    addrs: Vec<SocketAddr>,
    last_seen: String,
}

/// A transfer task running on this node (sending, receiving, or waiting to
/// resume).
struct Running {
    /// The user cancelled.
    cancel: CancellationToken,
    /// Cut the current connection without telling the peer (as a drop).
    kill: CancellationToken,
    /// Resume now instead of waiting out the back-off.
    wake: Arc<Notify>,
    _awake: Option<AwakeGuard>,
}

#[derive(Clone)]
struct Ctl {
    cancel: CancellationToken,
    wake: Arc<Notify>,
}

struct Approval {
    tx: oneshot::Sender<Decision>,
    /// Bytes still to arrive, for the free-space check.
    needed: u64,
    /// A resumed transfer keeps its original folder.
    fixed_dest: Option<PathBuf>,
}

struct PairSlot {
    device_id: String,
    decide: Option<oneshot::Sender<bool>>,
    cancel: CancellationToken,
}

enum Decision {
    Accept(PathBuf),
    Decline,
}

type ConflictKey = (String, String);

struct Inner {
    id: Identity,
    acceptor: TlsAcceptor,
    connector: TlsConnector,
    store: Arc<Store>,
    events: Arc<dyn EventSink>,
    name: Mutex<String>,
    os_version: Option<String>,
    port: u16,
    downloads_dir: PathBuf,
    trash: Trash,
    peers: Mutex<HashMap<String, Peer>>,
    pairings: Mutex<HashMap<String, PairSlot>>,
    approvals: Mutex<HashMap<String, Approval>>,
    conflicts: Mutex<HashMap<ConflictKey, oneshot::Sender<(ConflictPolicy, bool)>>>,
    running: Mutex<HashMap<String, Running>>,
    selections: Mutex<HashMap<String, Arc<Selection>>>,
    sent_from: Mutex<HashMap<String, String>>,
    discovery: Mutex<Option<Discovery>>,
    visible: std::sync::atomic::AtomicBool,
    shutdown: CancellationToken,
    tuning: Mutex<Tuning>,
    fault: Mutex<Option<Fault>>,
    /// Behave like a protocol 1 build (tests).
    legacy: AtomicBool,
    keep_awake: AtomicBool,
    bandwidth_kbps: AtomicU32,
    default_dest: Mutex<Option<PathBuf>>,
    free_space: Mutex<Arc<FreeSpaceFn>>,
    /// Another FilePorter was seen (mDNS or an incoming connection).
    seen_peer: AtomicBool,
    /// When discovery started.
    discovery_since: Mutex<Option<Instant>>,
    /// After how long without any peer to suggest the firewall blocks us
    /// (Windows only by default).
    firewall_hint_after: Mutex<Option<Duration>>,
    /// Offers bigger than this (encoded) are sent in parts (tests lower it).
    offer_split_at: AtomicUsize,
}

/// Why sharing didn't start, for the commands to report.
static START_ERROR: Mutex<Option<AppError>> = Mutex::new(None);

fn identity_error(e: IdentityError) -> AppError {
    match e {
        IdentityError::KeychainDenied(_) => {
            // Windows never asks about its Credential Manager.
            let message = if cfg!(windows) {
                "FilePorter couldn't use Windows Credential Manager, where it keeps your pairings. Quit and reopen FilePorter to try again."
            } else {
                "FilePorter needs Keychain access to keep your pairings. Quit and reopen FilePorter, then choose Always Allow when asked."
            };
            AppError::new(ErrorCode::PermissionDenied, message)
                .with_details(serde_json::json!({ "reason": "keychainDenied" }))
        }
        IdentityError::Io(e) => {
            tracing::error!(error = %e, "identity");
            AppError::internal("FilePorter couldn't set up this computer's sharing identity.")
        }
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

/// Names come from other computers: keep them short and printable.
fn clean_name(name: &str) -> String {
    let n: String = name.chars().filter(|c| !c.is_control()).take(64).collect();
    let n = n.trim();
    if n.is_empty() {
        "Unknown computer".into()
    } else {
        n.to_string()
    }
}

fn later(d: Duration) -> String {
    time::to_rfc3339(SystemTime::now() + d)
}

fn unreachable_err(who: &str) -> AppError {
    AppError::new(
        ErrorCode::PeerDisconnected,
        format!("Couldn't reach {who}. Check that both computers are on the same network and FilePorter is open on both."),
    )
}

fn disconnected(who: &str) -> AppError {
    AppError::new(
        ErrorCode::PeerDisconnected,
        format!("The connection to {who} was lost."),
    )
}

fn mismatch() -> AppError {
    AppError::new(
        ErrorCode::ProtocolMismatch,
        "The other computer runs a different version of FilePorter. Update both to the same version.",
    )
}

fn reject_msg(e: &AppError) -> Msg {
    Msg::Reject {
        code: e.code.as_str().to_string(),
        message: e.message.clone(),
    }
}

fn from_reject(code: &str, message: String) -> AppError {
    let code = serde_json::from_value(serde_json::Value::String(code.into()))
        .unwrap_or(ErrorCode::PeerDisconnected);
    AppError::new(code, message)
}

struct Session {
    stream: Stream,
    peer_id: String,
    hello: Hello,
    code: String,
    /// The peer's listening address.
    addr: SocketAddr,
    /// Protocol version both sides agreed on.
    protocol: u32,
    /// A second handle on the socket, to cut it from outside.
    killer: Option<std::net::TcpStream>,
}

/// Keep a second handle on the TCP socket so the connection can be cut
/// while its halves are busy elsewhere.
fn with_killer(tcp: TcpStream) -> std::io::Result<(TcpStream, Option<std::net::TcpStream>)> {
    let std = tcp.into_std()?;
    let killer = std.try_clone().ok();
    Ok((TcpStream::from_std(std)?, killer))
}

/// Open a TCP connection to the first of `addrs` that answers.
async fn tcp_any(addrs: &[SocketAddr], who: &str) -> Result<(TcpStream, SocketAddr), AppError> {
    let each = if addrs.len() > 1 {
        CONNECT_EACH_TIMEOUT
    } else {
        CONNECT_TIMEOUT
    };
    for &a in addrs {
        match timeout(each, TcpStream::connect(a)).await {
            Ok(Ok(t)) => return Ok((t, a)),
            _ => tracing::debug!(addr = %a, "not reachable at this address"),
        }
    }
    Err(unreachable_err(who))
}

/// A failure while receiving; `tell_peer` says whether the sender still
/// needs to hear about it (not when the sender caused it).
struct Fail(AppError, bool);

impl Node {
    /// Why the last [`Node::start`] failed, if it did (sharing commands
    /// report it, e.g. that Keychain access is needed).
    pub fn start_error() -> Option<AppError> {
        lock(&START_ERROR).clone()
    }

    pub async fn start(cfg: NodeConfig) -> Result<Node, AppError> {
        let res = Self::start_inner(cfg).await;
        *lock(&START_ERROR) = res.as_ref().err().cloned();
        res
    }

    async fn start_inner(cfg: NodeConfig) -> Result<Node, AppError> {
        let data_dir = cfg.data_dir.clone();
        let key_store = cfg.key_store.clone();
        let id = tokio::task::spawn_blocking(move || Identity::load(&data_dir, &key_store))
            .await
            .map_err(|_| {
                AppError::internal("FilePorter couldn't set up this computer's sharing identity.")
            })?
            .map_err(identity_error)?;
        let listener = match TcpListener::bind(("0.0.0.0", cfg.port)).await {
            Ok(l) => Ok(l),
            Err(_) if cfg.port != 0 => TcpListener::bind(("0.0.0.0", 0)).await,
            Err(e) => Err(e),
        }
        .map_err(|e| {
            tracing::error!(error = %e, "listen");
            AppError::internal("FilePorter couldn't start listening for other computers.")
        })?;
        let port = listener.local_addr().map(|a| a.port()).unwrap_or(0);
        let (acceptor, connector) = tls::endpoints(&id).map_err(|e| {
            tracing::error!(error = %e, "TLS setup");
            AppError::internal("FilePorter couldn't set up this computer's sharing identity.")
        })?;
        tracing::info!(port, device = %id.device_id, "sharing node listening");

        let node = Node(Arc::new(Inner {
            id,
            acceptor,
            connector,
            store: cfg.store,
            events: cfg.events,
            name: Mutex::new(cfg.name),
            os_version: cfg.os_version,
            port,
            downloads_dir: cfg.downloads_dir,
            trash: cfg.trash,
            peers: Default::default(),
            pairings: Default::default(),
            approvals: Default::default(),
            conflicts: Default::default(),
            running: Default::default(),
            selections: Default::default(),
            sent_from: Default::default(),
            discovery: Default::default(),
            visible: std::sync::atomic::AtomicBool::new(cfg.discoverable),
            shutdown: CancellationToken::new(),
            tuning: Mutex::new(Tuning::default()),
            fault: Mutex::new(None),
            legacy: AtomicBool::new(false),
            keep_awake: AtomicBool::new(true),
            bandwidth_kbps: AtomicU32::new(0),
            default_dest: Mutex::new(None),
            free_space: Mutex::new(Arc::new(crate::sys::free_space)),
            seen_peer: AtomicBool::new(false),
            discovery_since: Mutex::new(None),
            firewall_hint_after: Mutex::new(cfg!(windows).then_some(FIREWALL_HINT_AFTER)),
            offer_split_at: AtomicUsize::new(MAX_FRAME - 1024),
        }));

        let weak = Arc::downgrade(&node.0);
        let stop = node.0.shutdown.clone();
        tokio::spawn(async move {
            loop {
                let (tcp, remote) = tokio::select! {
                    _ = stop.cancelled() => break,
                    r = listener.accept() => match r {
                        Ok(x) => x,
                        Err(e) => {
                            tracing::warn!(error = %e, "accept failed");
                            tokio::time::sleep(Duration::from_millis(100)).await;
                            continue;
                        }
                    },
                };
                let Some(inner) = weak.upgrade() else { break };
                tokio::spawn(Node(inner).handle_incoming(tcp, remote));
            }
        });

        if cfg.discovery {
            if let Err(e) = node.discover_start() {
                tracing::warn!(error = %e.message, "discovery not started");
            }
        }

        // Delete partial files of transfers interrupted too long ago, now
        // and then hourly.
        let weak = Arc::downgrade(&node.0);
        let stop = node.0.shutdown.clone();
        tokio::spawn(async move {
            loop {
                match weak.upgrade() {
                    Some(inner) => {
                        Node(inner).purge_expired();
                    }
                    None => break,
                }
                tokio::select! {
                    _ = stop.cancelled() => break,
                    _ = tokio::time::sleep(Duration::from_secs(3600)) => {}
                }
            }
        });
        Ok(node)
    }

    // ------------------------------------------------------------ options

    /// "Keep this computer awake during transfers". Applies to transfers
    /// that start after the change.
    pub fn set_keep_awake(&self, on: bool) {
        self.0.keep_awake.store(on, Ordering::SeqCst);
    }

    /// Upload limit in kilobits per second; 0 = none. Applies at once.
    pub fn set_bandwidth_limit_kbps(&self, kbps: u32) {
        self.0.bandwidth_kbps.store(kbps, Ordering::SeqCst);
    }

    /// Default save folder shown on incoming-transfer cards; `None` = Downloads.
    pub fn set_default_dest(&self, dir: Option<PathBuf>) {
        *lock(&self.0.default_dest) = dir;
    }

    fn default_dest(&self) -> PathBuf {
        lock(&self.0.default_dest)
            .clone()
            .unwrap_or_else(|| self.0.downloads_dir.clone())
    }

    pub fn tuning(&self) -> Tuning {
        lock(&self.0.tuning).clone()
    }

    #[doc(hidden)]
    pub fn set_tuning(&self, t: Tuning) {
        *lock(&self.0.tuning) = t;
    }

    #[doc(hidden)]
    pub fn set_fault(&self, f: Option<Fault>) {
        *lock(&self.0.fault) = f;
    }

    /// Talk only protocol 1, exactly like an older build (tests).
    #[doc(hidden)]
    pub fn set_legacy_protocol(&self, on: bool) {
        self.0.legacy.store(on, Ordering::SeqCst);
    }

    #[doc(hidden)]
    pub fn set_free_space_provider(&self, f: Arc<FreeSpaceFn>) {
        *lock(&self.0.free_space) = f;
    }

    fn max_protocol(&self) -> u32 {
        if self.0.legacy.load(Ordering::SeqCst) {
            1
        } else {
            PROTOCOL_VERSION
        }
    }

    /// This computer's ID, name, addresses and port, for "Add by IP".
    pub fn device_self(&self) -> DeviceSelf {
        DeviceSelf {
            device_id: self.0.id.device_id.clone(),
            name: self.name(),
            addresses: crate::sys::local_addresses(),
            port: self.0.port,
        }
    }

    pub fn device_id(&self) -> &str {
        &self.0.id.device_id
    }

    pub fn port(&self) -> u16 {
        self.0.port
    }

    fn name(&self) -> String {
        lock(&self.0.name).clone()
    }

    /// Device name changed in Settings: used for new connections and
    /// re-advertised on the network at once.
    pub fn set_name(&self, name: &str) {
        *lock(&self.0.name) = name.to_string();
        if let Some(d) = lock(&self.0.discovery).as_mut() {
            if let Err(e) = d.set_name(name) {
                tracing::warn!(error = %e.message, "couldn't re-advertise the new name");
            }
        }
    }

    /// "Visible to nearby computers" setting. Hidden: not advertised, and
    /// pairing requests from new computers are refused. Trusted computers
    /// can still connect, and this computer still sees others.
    pub fn set_discoverable(&self, visible: bool) {
        self.0
            .visible
            .store(visible, std::sync::atomic::Ordering::SeqCst);
        if let Some(d) = lock(&self.0.discovery).as_mut() {
            if let Err(e) = d.set_visible(visible) {
                tracing::warn!(error = %e.message, "couldn't change visibility");
            }
        }
    }

    pub fn is_discoverable(&self) -> bool {
        self.0.visible.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Stop at once: transfers are cut (as "FilePorter was closed") and
    /// discovery stops. See [`Node::shutdown_gracefully`] for app exit.
    pub fn shutdown(&self) {
        self.0.shutdown.cancel();
        lock(&self.0.discovery).take();
    }

    /// App exit: say goodbye on the network so other computers drop this one
    /// at once, cut running transfers so each records where it stopped (a
    /// receiver flushes its partial file, so resuming loses nothing), and
    /// wait for that, but never longer than `within`.
    pub async fn shutdown_gracefully(&self, within: Duration) {
        let deadline = Instant::now() + within;
        self.0.shutdown.cancel();
        let discovery = lock(&self.0.discovery).take();
        let goodbye = tokio::task::spawn_blocking(move || {
            if let Some(mut d) = discovery {
                d.close(Duration::from_millis(500));
            }
        });
        while !lock(&self.0.running).is_empty() && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let left = deadline.saturating_duration_since(Instant::now());
        let _ = timeout(left, goodbye).await;
        let still = lock(&self.0.running).len();
        if still > 0 {
            tracing::warn!(
                transfers = still,
                "quit before every transfer saved its place"
            );
        }
    }

    /// Send offers bigger than `bytes` in parts (tests; normally just under
    /// one frame).
    #[doc(hidden)]
    pub fn set_offer_split_at(&self, bytes: usize) {
        self.0.offer_split_at.store(bytes.max(64), Ordering::SeqCst);
    }

    /// Change when the "firewall may be blocking" hint appears (`None` =
    /// never). Windows only by default; tests set it anywhere.
    #[doc(hidden)]
    pub fn set_firewall_hint_after(&self, after: Option<Duration>) {
        *lock(&self.0.firewall_hint_after) = after;
    }

    /// Discovery has run for a while on Windows and found nobody, not even
    /// an incoming connection: the firewall is the likely cause.
    pub fn discovery_hint(&self) -> Option<AppError> {
        let after = (*lock(&self.0.firewall_hint_after))?;
        let since = (*lock(&self.0.discovery_since))?;
        if self.0.seen_peer.load(Ordering::SeqCst) || since.elapsed() < after {
            return None;
        }
        Some(AppError::new(
            ErrorCode::DiscoveryBlocked,
            "No other computers have shown up yet. Windows Firewall may be blocking FilePorter: in Windows Security, open Firewall & network protection, choose “Allow an app through firewall” and allow FilePorter on Private networks. FilePorter keeps looking in the meantime.",
        ))
    }

    fn emit<T: serde::Serialize>(&self, name: &str, payload: &T) {
        emit(self.0.events.as_ref(), name, payload);
    }

    fn hello(&self, purpose: Purpose, protocol: u32) -> Msg {
        Msg::Hello(Hello {
            protocol,
            name: self.name(),
            os: Os::current(),
            os_version: self.0.os_version.clone(),
            port: self.0.port,
            purpose,
        })
    }

    // ------------------------------------------------------------ devices

    /// Start advertising and browsing (idempotent). Once it has run for a
    /// while without finding anyone on Windows, this returns the firewall
    /// hint as an `E_DISCOVERY_BLOCKED` error (discovery keeps running).
    pub fn discover_start(&self) -> Result<(), AppError> {
        let mut slot = lock(&self.0.discovery);
        if slot.is_some() {
            drop(slot);
            return match self.discovery_hint() {
                Some(e) => Err(e),
                None => Ok(()),
            };
        }
        {
            let weak = Arc::downgrade(&self.0);
            *slot = Some(Discovery::start(
                &self.0.id.device_id,
                &self.name(),
                Os::current(),
                self.0.port,
                self.is_discoverable(),
                move |f| {
                    if let Some(inner) = weak.upgrade() {
                        Node(inner).on_found(f);
                    }
                },
            )?);
            lock(&self.0.discovery_since).get_or_insert_with(Instant::now);
        }
        Ok(())
    }

    fn on_found(&self, f: Found) {
        match f {
            Found::Up {
                device_id,
                name,
                os,
                addrs,
            } => {
                self.0.seen_peer.store(true, Ordering::SeqCst);
                // Keep the OS version learned over TLS, if any.
                let os_version = lock(&self.0.peers)
                    .get(&device_id)
                    .and_then(|p| p.os_version.clone());
                self.remember(&device_id, &name, os, os_version, addrs);
            }
            Found::Down { device_id } => {
                if lock(&self.0.peers).remove(&device_id).is_none() {
                    return;
                }
                match self.device(&device_id) {
                    Some(d) => self.emit(ev::DEVICE_UPDATED, &DeviceEvent { device: d }),
                    None => self.emit(ev::DEVICE_LOST, &DeviceLost { device_id }),
                }
            }
        }
    }

    /// Record a sighting (addresses best first) and tell the UI.
    fn remember(
        &self,
        id: &str,
        name: &str,
        os: Os,
        os_version: Option<String>,
        addrs: Vec<SocketAddr>,
    ) {
        if id == self.0.id.device_id || addrs.is_empty() {
            return;
        }
        let addr = addrs[0];
        let name = clean_name(name);
        let now = time::now();
        let new = lock(&self.0.peers)
            .insert(
                id.to_string(),
                Peer {
                    name: name.clone(),
                    os,
                    os_version,
                    addrs,
                    last_seen: now.clone(),
                },
            )
            .is_none();
        let _ = self
            .0
            .store
            .device_seen(id, &name, Some(&addr.to_string()), &now);
        if new {
            tracing::info!(device = %id, %addr, "device found");
        }
        if let Some(d) = self.device(id) {
            let event = if new && d.state == DeviceState::New {
                ev::DEVICE_FOUND
            } else {
                ev::DEVICE_UPDATED
            };
            self.emit(event, &DeviceEvent { device: d });
        }
    }

    /// A device that connected to us, or that we reached: put the address
    /// that worked first, keeping the others.
    fn remember_working(&self, id: &str, hello: &Hello, addr: SocketAddr) {
        let mut addrs = vec![addr];
        if let Some(p) = lock(&self.0.peers).get(id) {
            addrs.extend(p.addrs.iter().filter(|a| **a != addr));
        }
        self.remember(id, &hello.name, hello.os, hello.os_version.clone(), addrs);
    }

    fn device(&self, id: &str) -> Option<Device> {
        let peer = lock(&self.0.peers).get(id).map(|p| {
            (
                p.name.clone(),
                p.os,
                p.os_version.clone(),
                p.addrs[0],
                p.last_seen.clone(),
            )
        });
        let pairing = lock(&self.0.pairings).values().any(|s| s.device_id == id);
        let trusted = self.0.store.device_get(id).ok().flatten();
        match (trusted, peer) {
            (Some(t), p) => Some(Device {
                device_id: t.id.clone(),
                name: p.as_ref().map(|p| p.0.clone()).unwrap_or(t.name),
                os: t.os,
                os_version: t.os_version,
                state: if p.is_some() {
                    DeviceState::Trusted
                } else {
                    DeviceState::Unavailable
                },
                address: p.as_ref().map(|p| p.3.ip().to_string()).or_else(|| {
                    t.last_address
                        .and_then(|a| a.parse::<SocketAddr>().ok())
                        .map(|a| a.ip().to_string())
                }),
                last_seen_at: p.map(|p| p.4).or(t.last_seen_at),
                fingerprint: t.fingerprint,
            }),
            (None, Some((name, os, os_version, addr, seen))) => Some(Device {
                device_id: id.to_string(),
                name,
                os,
                os_version,
                state: if pairing {
                    DeviceState::Pairing
                } else {
                    DeviceState::New
                },
                address: Some(addr.ip().to_string()),
                last_seen_at: Some(seen),
                fingerprint: fingerprint_of(id),
            }),
            (None, None) => None,
        }
    }

    /// Paired devices (reachable or not) and unpaired devices seen on the
    /// network. Paired first, then by name.
    pub fn devices_list(&self) -> Vec<Device> {
        let mut ids: Vec<String> = lock(&self.0.peers).keys().cloned().collect();
        if let Ok(trusted) = self.0.store.devices_trusted() {
            ids.extend(trusted.into_iter().map(|d| d.id));
        }
        ids.sort();
        ids.dedup();
        let mut out: Vec<Device> = ids.iter().filter_map(|id| self.device(id)).collect();
        out.sort_by_key(|d| {
            let paired = matches!(d.state, DeviceState::Trusted | DeviceState::Unavailable);
            (!paired, d.name.to_lowercase())
        });
        out
    }

    fn display_name(&self, id: &str) -> String {
        lock(&self.0.peers)
            .get(id)
            .map(|p| p.name.clone())
            .or_else(|| self.0.store.device_get(id).ok().flatten().map(|d| d.name))
            .unwrap_or_else(|| "the other computer".into())
    }

    /// Where a device may be reached, best first: what discovery or the last
    /// connection said, then the address stored when it was last seen.
    fn addresses_of(&self, id: &str) -> Vec<SocketAddr> {
        let mut out: Vec<SocketAddr> = lock(&self.0.peers)
            .get(id)
            .map(|p| p.addrs.clone())
            .unwrap_or_default();
        let stored: Option<SocketAddr> = self
            .0
            .store
            .device_get(id)
            .ok()
            .flatten()
            .and_then(|d| d.last_address?.parse().ok());
        if let Some(a) = stored.filter(|a| !out.contains(a)) {
            out.push(a);
        }
        out
    }

    /// A connection to `id` worked at `addr`: try it first next time.
    fn promote(&self, id: &str, addr: SocketAddr) {
        let mut peers = lock(&self.0.peers);
        if let Some(p) = peers.get_mut(id) {
            if p.addrs.first() != Some(&addr) {
                p.addrs.retain(|a| *a != addr);
                p.addrs.insert(0, addr);
                let (name, now) = (p.name.clone(), time::now());
                drop(peers);
                let _ = self
                    .0
                    .store
                    .device_seen(id, &name, Some(&addr.to_string()), &now);
            }
        }
    }

    /// Fallback when discovery is blocked: connect to an address directly.
    pub async fn add_manual(&self, host: &str, port: Option<u16>) -> Result<Device, AppError> {
        let host = host.trim();
        if host.is_empty() {
            return Err(AppError::invalid_input(
                "Enter the other computer's IP address or name.",
            ));
        }
        let port = port.unwrap_or(DEFAULT_PORT);
        let not_found = || {
            AppError::new(
                ErrorCode::PeerDisconnected,
                format!("Couldn't find a computer called \"{host}\" on this network."),
            )
        };
        let addrs: Vec<SocketAddr> = tokio::net::lookup_host((host, port))
            .await
            .map_err(|_| not_found())?
            .collect();
        // We listen on IPv4; prefer it (e.g. "localhost" may list ::1 first).
        let addr = addrs
            .iter()
            .find(|a| a.is_ipv4())
            .or(addrs.first())
            .copied()
            .ok_or_else(not_found)?;
        let sess = self.connect(&[addr], Purpose::Probe, host).await?;
        if sess.peer_id == self.0.id.device_id {
            return Err(AppError::invalid_input("That address is this computer."));
        }
        self.0.seen_peer.store(true, Ordering::SeqCst);
        self.remember_working(&sess.peer_id, &sess.hello, addr);
        self.device(&sess.peer_id)
            .ok_or_else(|| AppError::internal("Device list update failed."))
    }

    /// Unpair. The device stays in the list as New while it's on the network.
    pub fn forget(&self, id: &str) -> Result<(), AppError> {
        let was_trusted = self.0.store.device_forget(id)?;
        if !was_trusted {
            return Err(AppError::not_found("That computer isn't paired."));
        }
        match self.device(id) {
            Some(d) => self.emit(ev::DEVICE_UPDATED, &DeviceEvent { device: d }),
            None => self.emit(
                ev::DEVICE_LOST,
                &DeviceLost {
                    device_id: id.to_string(),
                },
            ),
        }
        Ok(())
    }

    // ---------------------------------------------------------- connections

    /// Connect with the newest protocol, trying the addresses in order; if
    /// an older build refuses the protocol, try again with the oldest one
    /// still supported.
    async fn connect(
        &self,
        addrs: &[SocketAddr],
        purpose: Purpose,
        who: &str,
    ) -> Result<Session, AppError> {
        let mine = self.max_protocol();
        let (tcp, addr) = tcp_any(addrs, who).await?;
        let sess = match self.connect_v(tcp, addr, purpose, who, mine).await {
            Err(e) if e.code == ErrorCode::ProtocolMismatch && mine > MIN_PROTOCOL_VERSION => {
                tracing::info!(%addr, "older FilePorter on the other side; using protocol 1");
                let (tcp, addr) = tcp_any(&[addr], who).await?;
                self.connect_v(tcp, addr, purpose, who, MIN_PROTOCOL_VERSION)
                    .await
            }
            r => r,
        }?;
        if addrs.len() > 1 {
            self.promote(&sess.peer_id, sess.addr);
        }
        Ok(sess)
    }

    async fn connect_v(
        &self,
        tcp: TcpStream,
        addr: SocketAddr,
        purpose: Purpose,
        who: &str,
        protocol: u32,
    ) -> Result<Session, AppError> {
        let _ = tcp.set_nodelay(true);
        let (tcp, killer) = with_killer(tcp).map_err(|_| unreachable_err(who))?;
        let tls = timeout(
            HANDSHAKE_TIMEOUT,
            self.0.connector.connect(tls::server_name(), tcp),
        )
        .await
        .map_err(|_| unreachable_err(who))?
        .map_err(|e| {
            tracing::warn!(error = %e, "TLS handshake failed");
            unreachable_err(who)
        })?;
        let (peer_id, code) = {
            let conn = tls.get_ref().1;
            let peer = conn
                .peer_certificates()
                .and_then(|c| c.first())
                .map(|c| device_id_of(c));
            let code = tls::pairing_code(|out, label| {
                conn.export_keying_material(out, label, None).map(|_| ())
            });
            (peer, code)
        };
        let (Some(peer_id), Some(code)) = (peer_id, code) else {
            return Err(unreachable_err(who));
        };
        let mut stream: Stream = tls.into();
        write_msg(&mut stream, &self.hello(purpose, protocol))
            .await
            .map_err(|_| unreachable_err(who))?;
        match timeout(HANDSHAKE_TIMEOUT, read_msg(&mut stream)).await {
            Ok(Ok(Msg::Hello(h))) if (MIN_PROTOCOL_VERSION..=protocol).contains(&h.protocol) => {
                Ok(Session {
                    stream,
                    peer_id,
                    protocol: h.protocol,
                    hello: h,
                    code,
                    addr,
                    killer,
                })
            }
            Ok(Ok(Msg::Hello(_))) => Err(mismatch()),
            Ok(Ok(Msg::Reject { code, message })) => Err(from_reject(&code, message)),
            _ => Err(unreachable_err(who)),
        }
    }

    async fn handle_incoming(self, tcp: TcpStream, remote: SocketAddr) {
        let _ = tcp.set_nodelay(true);
        let Ok((tcp, killer)) = with_killer(tcp) else {
            return;
        };
        let tls = match timeout(HANDSHAKE_TIMEOUT, self.0.acceptor.accept(tcp)).await {
            Ok(Ok(t)) => t,
            _ => {
                tracing::debug!(%remote, "incoming TLS handshake failed");
                return;
            }
        };
        let (peer_id, code) = {
            let conn = tls.get_ref().1;
            let peer = conn
                .peer_certificates()
                .and_then(|c| c.first())
                .map(|c| device_id_of(c));
            let code = tls::pairing_code(|out, label| {
                conn.export_keying_material(out, label, None).map(|_| ())
            });
            (peer, code)
        };
        let (Some(peer_id), Some(code)) = (peer_id, code) else {
            return;
        };
        let mut stream: Stream = tls.into();
        let hello = match timeout(HANDSHAKE_TIMEOUT, read_msg(&mut stream)).await {
            Ok(Ok(Msg::Hello(h))) => h,
            _ => return,
        };
        // Answer with the lower version. A legacy (protocol 1) build accepts
        // nothing else, as older builds did.
        let mine = self.max_protocol();
        let ok = if mine == 1 {
            hello.protocol == 1
        } else {
            hello.protocol >= MIN_PROTOCOL_VERSION
        };
        if !ok {
            let _ = write_msg(&mut stream, &reject_msg(&mismatch())).await;
            return;
        }
        let protocol = hello.protocol.min(mine);
        if peer_id == self.0.id.device_id {
            return;
        }
        let addr = SocketAddr::new(remote.ip(), hello.port);
        self.0.seen_peer.store(true, Ordering::SeqCst);
        match hello.purpose {
            Purpose::Probe => {
                self.remember_working(&peer_id, &hello, addr);
                let _ = write_msg(&mut stream, &self.hello(Purpose::Probe, protocol)).await;
            }
            Purpose::Pair if !self.is_discoverable() => {
                let e = AppError::new(
                    ErrorCode::PairingFailed,
                    "That computer is hidden from nearby computers. Turn on “Visible to nearby computers” in its Settings, then try again.",
                );
                let _ = write_msg(&mut stream, &reject_msg(&e)).await;
            }
            Purpose::Pair => {
                self.remember_working(&peer_id, &hello, addr);
                if write_msg(&mut stream, &self.hello(Purpose::Pair, protocol))
                    .await
                    .is_err()
                {
                    return;
                }
                let pid = ids::new_id(ids::PAIRING);
                let (rx, cancel) = self.register_pairing(&pid, &peer_id);
                let device = self.device(&peer_id);
                if let Some(device) = device {
                    self.emit(
                        ev::DEVICE_UPDATED,
                        &DeviceEvent {
                            device: device.clone(),
                        },
                    );
                    self.emit(
                        ev::PAIR_INCOMING,
                        &PairIncoming {
                            pairing_id: pid.clone(),
                            device,
                            code: code.clone(),
                            expires_at: later(PAIRING_TTL),
                        },
                    );
                }
                self.pairing_session(
                    Session {
                        stream,
                        peer_id,
                        hello,
                        code,
                        addr,
                        protocol,
                        killer,
                    },
                    pid,
                    rx,
                    cancel,
                )
                .await;
            }
            Purpose::Transfer => match self.0.store.device_get(&peer_id).ok().flatten() {
                Some(dev) => {
                    if write_msg(&mut stream, &self.hello(Purpose::Transfer, protocol))
                        .await
                        .is_ok()
                    {
                        self.remember_working(&peer_id, &hello, addr);
                        let sess = Session {
                            stream,
                            peer_id,
                            hello,
                            code,
                            addr,
                            protocol,
                            killer,
                        };
                        self.run_receive(sess, dev).await;
                    }
                }
                None => {
                    let e = AppError::new(
                        ErrorCode::NotPaired,
                        "This computer isn't paired with yours any more. Pair them again to send files.",
                    );
                    let _ = write_msg(&mut stream, &reject_msg(&e)).await;
                }
            },
        }
    }

    // ------------------------------------------------------------- pairing

    fn register_pairing(
        &self,
        pid: &str,
        device_id: &str,
    ) -> (oneshot::Receiver<bool>, CancellationToken) {
        let (tx, rx) = oneshot::channel();
        let cancel = CancellationToken::new();
        lock(&self.0.pairings).insert(
            pid.to_string(),
            PairSlot {
                device_id: device_id.to_string(),
                decide: Some(tx),
                cancel: cancel.clone(),
            },
        );
        (rx, cancel)
    }

    /// Start pairing with a device in the list. Show the returned code and
    /// ask the user to confirm it matches the other screen.
    pub async fn pair_request(&self, device_id: &str) -> Result<PairingStarted, AppError> {
        let who = self.display_name(device_id);
        let addrs = self.addresses_of(device_id);
        if addrs.is_empty() {
            return Err(AppError::not_found(
                "That computer isn't on the network any more.",
            ));
        }
        let sess = self
            .connect(&addrs, Purpose::Pair, &who)
            .await
            .map_err(|e| match e.code {
                ErrorCode::PeerDisconnected => AppError::new(ErrorCode::PairingFailed, e.message),
                _ => e,
            })?;
        if sess.peer_id != device_id {
            return Err(AppError::new(
                ErrorCode::PairingFailed,
                "A different computer answered at that address. Refresh the device list and try again.",
            ));
        }
        let pid = ids::new_id(ids::PAIRING);
        let started = PairingStarted {
            pairing_id: pid.clone(),
            device_id: device_id.to_string(),
            code: sess.code.clone(),
            expires_at: later(PAIRING_TTL),
        };
        let (rx, cancel) = self.register_pairing(&pid, device_id);
        if let Some(d) = self.device(device_id) {
            self.emit(ev::DEVICE_UPDATED, &DeviceEvent { device: d });
        }
        let node = self.clone();
        tokio::spawn(async move { node.pairing_session(sess, pid, rx, cancel).await });
        Ok(started)
    }

    /// The local user's verdict after comparing codes.
    pub fn pair_respond(&self, pairing_id: &str, accept: bool) -> Result<(), AppError> {
        let tx = lock(&self.0.pairings)
            .get_mut(pairing_id)
            .and_then(|s| s.decide.take())
            .ok_or_else(|| {
                AppError::new(
                    ErrorCode::PairingFailed,
                    "This pairing request has expired. Start pairing again.",
                )
            })?;
        let _ = tx.send(accept);
        Ok(())
    }

    pub fn pair_cancel(&self, pairing_id: &str) {
        if let Some(s) = lock(&self.0.pairings).get(pairing_id) {
            s.cancel.cancel();
        }
    }

    async fn pairing_session(
        &self,
        sess: Session,
        pid: String,
        mut rx: oneshot::Receiver<bool>,
        cancel: CancellationToken,
    ) {
        let Session {
            stream,
            peer_id,
            hello,
            addr,
            ..
        } = sess;
        let who = clean_name(&hello.name);
        let (rd, mut wr) = tokio::io::split(stream);
        let mut msgs = spawn_reader(rd);
        let deadline = tokio::time::sleep(PAIRING_TTL);
        tokio::pin!(deadline);
        let (mut local, mut remote) = (None::<bool>, None::<bool>);

        let (outcome, error) = loop {
            tokio::select! {
                _ = cancel.cancelled() => {
                    let _ = write_msg(&mut wr, &Msg::PairDecision { accept: false }).await;
                    break (PairOutcome::Rejected, None);
                }
                r = &mut rx, if local.is_none() => {
                    let v = r.unwrap_or(false);
                    local = Some(v);
                    if write_msg(&mut wr, &Msg::PairDecision { accept: v }).await.is_err() {
                        break (PairOutcome::Failed, Some(AppError::new(ErrorCode::PairingFailed, format!("The connection to {who} was lost."))));
                    }
                    if !v {
                        break (PairOutcome::Rejected, None);
                    }
                }
                m = msgs.recv(), if remote.is_none() => match m {
                    Some(Ok(Msg::PairDecision { accept })) => {
                        remote = Some(accept);
                        if !accept {
                            break (PairOutcome::Rejected, None);
                        }
                    }
                    _ => break (PairOutcome::Failed, Some(AppError::new(ErrorCode::PairingFailed, format!("{who} stopped responding.")))),
                },
                _ = &mut deadline => break (PairOutcome::TimedOut, None),
            }
            if local == Some(true) && remote == Some(true) {
                break (PairOutcome::Approved, None);
            }
        };
        let _ = wr.shutdown().await;
        lock(&self.0.pairings).remove(&pid);

        let (outcome, error) = if outcome == PairOutcome::Approved {
            let now = time::now();
            let rec = DeviceRecord {
                id: peer_id.clone(),
                name: who.clone(),
                os: hello.os,
                os_version: hello.os_version.clone(),
                fingerprint: fingerprint_of(&peer_id),
                trusted_at: now.clone(),
                last_seen_at: Some(now),
                last_address: Some(addr.to_string()),
            };
            match self.0.store.device_trust(&rec) {
                Ok(()) => (outcome, None),
                Err(e) => (PairOutcome::Failed, Some(AppError::from(e))),
            }
        } else {
            (outcome, error)
        };
        tracing::info!(?outcome, peer = %peer_id, "pairing finished");
        self.emit(
            ev::PAIR_RESULT,
            &PairResult {
                pairing_id: pid,
                device_id: peer_id.clone(),
                outcome,
                error,
            },
        );
        if let Some(d) = self.device(&peer_id) {
            self.emit(ev::DEVICE_UPDATED, &DeviceEvent { device: d });
        }
    }

    // ------------------------------------------------------- transfer state

    fn track(&self, tid: &str) -> Ctl {
        let ctl = Ctl {
            cancel: CancellationToken::new(),
            wake: Arc::new(Notify::new()),
        };
        let awake = self
            .0
            .keep_awake
            .load(Ordering::SeqCst)
            .then(AwakeGuard::acquire);
        lock(&self.0.running).insert(
            tid.to_string(),
            Running {
                cancel: ctl.cancel.clone(),
                kill: CancellationToken::new(),
                wake: ctl.wake.clone(),
                _awake: awake,
            },
        );
        ctl
    }

    /// The token that cuts this transfer's current connection.
    fn set_kill(&self, tid: &str, kill: CancellationToken) {
        if let Some(r) = lock(&self.0.running).get_mut(tid) {
            r.kill = kill;
        }
    }

    fn untrack(&self, tid: &str) {
        lock(&self.0.running).remove(tid);
    }

    fn is_running(&self, tid: &str) -> bool {
        lock(&self.0.running).contains_key(tid)
    }

    fn set_state(&self, tid: &str, state: TransferState, verified: bool, error: Option<AppError>) {
        if let Err(e) = self
            .0
            .store
            .transfer_set_state(tid, state, verified, error.as_ref())
        {
            tracing::error!(error = %e, "transfer state not saved");
        }
        self.emit(
            ev::TRANSFER_STATE,
            &TransferStateChanged {
                transfer_id: tid.to_string(),
                state,
                error,
                reason: None,
            },
        );
    }

    fn set_interrupted(&self, tid: &str, reason: InterruptReason, error: AppError) {
        if let Err(e) = self
            .0
            .store
            .transfer_set_interrupted(tid, reason, Some(&error))
        {
            tracing::error!(error = %e, "transfer state not saved");
        }
        let _ = self.0.store.resume_touch(tid);
        tracing::info!(transfer = tid, ?reason, "transfer interrupted");
        self.emit(
            ev::TRANSFER_STATE,
            &TransferStateChanged {
                transfer_id: tid.to_string(),
                state: TransferState::Interrupted,
                error: Some(error),
                reason: Some(reason),
            },
        );
    }

    fn has_resume(&self, tid: &str) -> bool {
        matches!(self.0.store.resume_get(tid), Ok(Some(_)))
    }

    /// Record how a session ended. A drop with resume data on file leaves
    /// the transfer `interrupted` (returns true); anything else is final and
    /// clears the resume data and partial file.
    fn conclude(&self, tid: &str, res: Result<(), AppError>) -> bool {
        match res {
            Ok(()) => {
                self.forget_resume(tid);
                tracing::info!(transfer = tid, "transfer completed");
                self.set_state(tid, TransferState::Completed, true, None);
                false
            }
            Err(e) => {
                if let Some(reason) = reason_of(&e).filter(|_| self.has_resume(tid)) {
                    let e = AppError::new(
                        e.code,
                        format!("{} It can continue where it stopped.", e.message),
                    )
                    .with_details(e.details.clone().unwrap_or_default());
                    self.set_interrupted(tid, reason, e);
                    return true;
                }
                self.forget_resume(tid);
                let state = match e.code {
                    ErrorCode::Cancelled => TransferState::Cancelled,
                    ErrorCode::TransferDeclined => TransferState::Declined,
                    _ => TransferState::Failed,
                };
                tracing::info!(transfer = tid, ?state, "transfer finished");
                self.set_state(tid, state, false, Some(e));
                false
            }
        }
    }

    /// Delete a transfer's resume data and the partial file it kept.
    fn forget_resume(&self, tid: &str) {
        if let Ok(Some(rec)) = self.0.store.resume_get(tid) {
            if let Some(target) = kept_target(&rec) {
                // SAFE: removes or finalises a partial download (.part) that this transfer created
                let _ = std::fs::remove_file(part_path(&target));
                // Older builds named it "name.fporter-part".
                // SAFE: removes or finalises a partial download (.part) that this transfer created
                let _ = std::fs::remove_file(legacy_part_path(&target));
            }
            let _ = self.0.store.resume_delete(tid);
        }
    }

    /// Cancel a transfer in either direction. Idempotent. An interrupted
    /// transfer that isn't running is cancelled here, its partial file
    /// deleted, and the other computer told if it can be reached.
    pub fn transfer_cancel(&self, tid: &str) {
        if let Some(r) = lock(&self.0.running).get(tid) {
            r.cancel.cancel();
            return;
        }
        if let Ok(Some(t)) = self.0.store.transfer_get(tid) {
            if t.state == TransferState::Interrupted {
                self.cancel_idle(tid, &t.device_id);
            }
        }
    }

    /// Cancel an interrupted transfer with no connection open.
    fn cancel_idle(&self, tid: &str, device_id: &str) {
        self.forget_resume(tid);
        self.set_state(
            tid,
            TransferState::Cancelled,
            false,
            Some(AppError::cancelled()),
        );
        let node = self.clone();
        let (tid, device_id) = (tid.to_string(), device_id.to_string());
        tokio::spawn(async move { node.tell_forget(&tid, &device_id).await });
    }

    /// Best effort: tell the other computer to drop an interrupted transfer.
    async fn tell_forget(&self, tid: &str, device_id: &str) {
        let addrs = self.addresses_of(device_id);
        if addrs.is_empty() {
            return;
        }
        let who = self.display_name(device_id);
        let Ok(mut sess) = self.connect(&addrs, Purpose::Transfer, &who).await else {
            return;
        };
        if sess.peer_id != device_id || sess.protocol < 2 {
            return;
        }
        let msg = Msg::Forget {
            transfer_id: tid.to_string(),
        };
        let _ = write_msg(&mut sess.stream, &msg).await;
        let _ = sess.stream.shutdown().await;
    }

    /// The other computer cancelled an interrupted transfer.
    fn on_forget(&self, dev: &DeviceRecord, tid: &str, who: &str) {
        let Ok(Some(t)) = self.0.store.transfer_get(tid) else {
            return;
        };
        if t.device_id != dev.id || is_terminal(t.state) {
            return;
        }
        if let Some(r) = lock(&self.0.running).get(tid) {
            r.cancel.cancel();
            return;
        }
        self.forget_resume(tid);
        self.set_state(
            tid,
            TransferState::Cancelled,
            false,
            Some(AppError::new(
                ErrorCode::Cancelled,
                format!("{who} cancelled the transfer."),
            )),
        );
    }

    /// Delete partial files of transfers interrupted longer than
    /// `keep_partial_for` ago; those transfers fail. Returns how many.
    pub fn purge_expired(&self) -> usize {
        let keep = self.tuning().keep_partial_for;
        let cutoff = time::to_rfc3339(SystemTime::now() - keep);
        let old = self.0.store.resume_older_than(&cutoff).unwrap_or_default();
        let mut n = 0;
        for rec in old {
            if self.is_running(&rec.transfer_id) {
                continue;
            }
            self.forget_resume(&rec.transfer_id);
            let live = matches!(self.0.store.transfer_get(&rec.transfer_id), Ok(Some(t)) if !is_terminal(t.state));
            if live {
                self.set_state(
                    &rec.transfer_id,
                    TransferState::Failed,
                    false,
                    Some(AppError::new(
                        ErrorCode::PeerDisconnected,
                        "This transfer was interrupted too long ago, so its partial files were deleted. Send it again.",
                    )),
                );
            }
            n += 1;
        }
        n
    }

    /// Open a transfer connection: heartbeat (protocol 2), and a watcher
    /// that cuts the socket on kill or app shutdown.
    fn open_link(&self, sess: Session, who: &str) -> Link {
        let t = self.tuning();
        let v2 = sess.protocol >= 2;
        let (rd, wr) = tokio::io::split(sess.stream);
        let msgs = spawn_reader_with(rd, v2.then_some(t.silence));
        let wr = Writer(Arc::new(tokio::sync::Mutex::new(wr)));
        let link = Link {
            wr: wr.clone(),
            msgs,
            v2,
            protocol: sess.protocol,
            who: who.to_string(),
            forced: Default::default(),
            sleep: Arc::new(SleepWatch::new(t.heartbeat)),
            stalled: Default::default(),
            killer: sess.killer.map(Arc::new),
            kill: CancellationToken::new(),
            stop: CancellationToken::new(),
        };
        // Watcher.
        if let Some(k) = link.killer.clone() {
            let (forced, stop, kill, shutdown) = (
                link.forced.clone(),
                link.stop.clone(),
                link.kill.clone(),
                self.0.shutdown.clone(),
            );
            tokio::spawn(async move {
                let reason = tokio::select! {
                    _ = stop.cancelled() => return,
                    _ = kill.cancelled() => InterruptReason::ConnectionLost,
                    _ = shutdown.cancelled() => InterruptReason::AppClosed,
                };
                *lock(&forced) = Some(reason);
                let _ = k.shutdown(std::net::Shutdown::Both);
            });
        }
        // Heartbeat, which also notices this computer sleeping (see
        // `SleepWatch`).
        if v2 {
            let (stop, sleep, stalled) =
                (link.stop.clone(), link.sleep.clone(), link.stalled.clone());
            tokio::spawn(async move {
                let mut tick = tokio::time::interval(t.heartbeat);
                tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                tick.tick().await;
                sleep.check();
                loop {
                    tokio::select! {
                        _ = stop.cancelled() => break,
                        _ = tick.tick() => {}
                    }
                    sleep.check();
                    if stalled.load(Ordering::SeqCst) {
                        continue;
                    }
                    let sent = tokio::select! {
                        _ = stop.cancelled() => break,
                        r = wr.send(&Msg::Ping) => r,
                    };
                    if sent.is_err() {
                        break;
                    }
                }
            });
        }
        link
    }

    // --------------------------------------------------------------- sending

    pub fn add_selection(&self, sel: Selection) -> PickedItems {
        let id = ids::new_id("sel");
        let picked = PickedItems {
            selection_id: Some(id.clone()),
            items: sel.items.clone(),
            total_bytes: sel.total_bytes,
        };
        lock(&self.0.selections).insert(id, Arc::new(sel));
        picked
    }

    pub async fn send(
        &self,
        device_id: &str,
        selection_id: &str,
    ) -> Result<TransferStarted, AppError> {
        let sel = lock(&self.0.selections)
            .get(selection_id)
            .cloned()
            .ok_or_else(|| AppError::not_found("Pick the files to send again."))?;
        let dev = self.0.store.device_get(device_id)?.ok_or_else(|| {
            AppError::new(
                ErrorCode::NotPaired,
                "Pair with this computer before sending files to it.",
            )
        })?;
        let tid = ids::new_id(ids::TRANSFER);
        let summary = TransferSummary {
            transfer_id: tid.clone(),
            direction: TransferDirection::Sent,
            device_id: dev.id.clone(),
            device_name: self.display_name(&dev.id),
            title: sel.title(),
            file_count: sel.files.len() as u32,
            total_bytes: sel.total_bytes,
            state: TransferState::Queued,
            verified: false,
            started_at: time::now(),
            finished_at: None,
            error: None,
            reason: None,
        };
        // Tens of thousands of rows: off the async threads, in a few
        // transactions.
        let (store, rec_tid, rec_sel) = (self.0.store.clone(), tid.clone(), sel.clone());
        tokio::task::spawn_blocking(move || -> Result<(), AppError> {
            store.transfer_insert(&summary)?;
            if let Err(e) = store.transfer_set_source(&rec_tid, &rec_sel.roots) {
                tracing::warn!(error = %e, "couldn't save what was sent (Retry after restart won't work)");
            }
            record_sent_items(&store, &rec_tid, &rec_sel);
            Ok(())
        })
        .await
        .map_err(|_| AppError::internal("The transfer couldn't be recorded."))??;
        lock(&self.0.sent_from).insert(tid.clone(), selection_id.to_string());
        let ctl = self.track(&tid);
        let node = self.clone();
        let id = tid.clone();
        tokio::spawn(async move { node.send_task(id, dev, Some(sel), ctl).await });
        Ok(TransferStarted { transfer_id: tid })
    }

    /// Send the same files again (from the beginning), as a new transfer.
    pub async fn retry(&self, tid: &str) -> Result<TransferStarted, AppError> {
        let t = self
            .0
            .store
            .transfer_get(tid)?
            .ok_or_else(|| AppError::not_found("That transfer no longer exists."))?;
        if t.direction != TransferDirection::Sent {
            return Err(AppError::invalid_input(
                "Only the sender can retry a transfer.",
            ));
        }
        let in_memory = lock(&self.0.sent_from)
            .get(tid)
            .cloned()
            .filter(|sel| lock(&self.0.selections).contains_key(sel));
        let sel = match in_memory {
            Some(sel) => sel,
            // After a restart: rebuild from what was picked, as it is now.
            None => {
                let roots = self
                    .0
                    .store
                    .transfer_source(tid)?
                    .filter(|r| !r.is_empty())
                    .ok_or_else(|| AppError::not_found("Pick the files again to resend them."))?;
                let rebuilt = Selection::build(&roots)?;
                self.add_selection(rebuilt).selection_id.unwrap_or_default()
            }
        };
        self.send(&t.device_id, &sel).await
    }

    /// Continue an interrupted transfer from where it stopped. On the
    /// sending side this reconnects at once; on the receiving side it asks
    /// the sender to. Idempotent while a resume is under way.
    pub async fn transfer_resume(&self, tid: &str) -> Result<(), AppError> {
        let t = self
            .0
            .store
            .transfer_get(tid)?
            .ok_or_else(|| AppError::not_found("That transfer no longer exists."))?;
        if t.direction == TransferDirection::Sent {
            return self.resume_sent(tid, None);
        }
        if self.is_running(tid) {
            return Ok(());
        }
        if t.state != TransferState::Interrupted {
            return Err(AppError::invalid_input(
                "Only an interrupted transfer can be resumed.",
            ));
        }
        if !self.has_resume(tid) {
            return Err(cant_resume());
        }
        let who = self.display_name(&t.device_id);
        let addrs = self.addresses_of(&t.device_id);
        if addrs.is_empty() {
            return Err(AppError::new(
                ErrorCode::PeerDisconnected,
                format!("{who} isn't available right now."),
            ));
        }
        let mut sess = self.connect(&addrs, Purpose::Transfer, &who).await?;
        if sess.peer_id != t.device_id {
            return Err(AppError::new(
                ErrorCode::NotPaired,
                format!("The computer answering at {who}'s address isn't the one you paired with."),
            ));
        }
        if sess.protocol < 2 {
            return Err(too_old(&who));
        }
        let ask = Msg::ResumeRequest {
            transfer_id: tid.to_string(),
        };
        write_msg(&mut sess.stream, &ask)
            .await
            .map_err(|_| unreachable_err(&who))?;
        let answer = timeout(HANDSHAKE_TIMEOUT, async {
            loop {
                match read_msg(&mut sess.stream).await {
                    Ok(Msg::Ping) => continue,
                    other => return other,
                }
            }
        })
        .await;
        let _ = sess.stream.shutdown().await;
        match answer {
            Ok(Ok(Msg::OfferReply { accept: true })) => Ok(()),
            Ok(Ok(Msg::Reject { code, message })) => Err(from_reject(&code, message)),
            _ => Err(unreachable_err(&who)),
        }
    }

    /// Start (or hurry up) resuming a sent transfer. `from` is the device
    /// that asked, if the request came over the network.
    fn resume_sent(&self, tid: &str, from: Option<&str>) -> Result<(), AppError> {
        let t = self
            .0
            .store
            .transfer_get(tid)?
            .filter(|t| t.direction == TransferDirection::Sent)
            .filter(|t| from.is_none_or(|d| d == t.device_id))
            .ok_or_else(|| AppError::not_found("That transfer no longer exists."))?;
        if let Some(r) = lock(&self.0.running).get(tid) {
            r.wake.notify_one();
            return Ok(());
        }
        if is_terminal(t.state) {
            return Err(AppError::invalid_input(
                "This transfer already ended. Use Retry to send it again.",
            ));
        }
        if !matches!(self.0.store.resume_get(tid)?, Some(r) if r.role == ResumeRole::Sender) {
            return Err(cant_resume());
        }
        let dev = self.0.store.device_get(&t.device_id)?.ok_or_else(|| {
            AppError::new(
                ErrorCode::NotPaired,
                "Pair with this computer again to continue.",
            )
        })?;
        let ctl = self.track(tid);
        let node = self.clone();
        let id = tid.to_string();
        tokio::spawn(async move { node.send_task(id, dev, None, ctl).await });
        Ok(())
    }

    /// One sending transfer from start to end: the first attempt, then, after
    /// a drop, automatic resumes with back-off for `auto_resume_for`.
    async fn send_task(
        &self,
        tid: String,
        dev: DeviceRecord,
        sel: Option<Arc<Selection>>,
        ctl: Ctl,
    ) {
        let t = self.tuning();
        let mut fresh = sel;
        let mut delay = t.backoff_first;
        let mut deadline = Instant::now() + t.auto_resume_for;
        let mut last_reason = InterruptReason::ConnectionLost;
        loop {
            let resuming = fresh.is_none();
            let res = match fresh.take() {
                Some(s) => self.do_send(&tid, &dev, SendPlan::Fresh(&s), &ctl).await,
                None => self.do_send(&tid, &dev, SendPlan::Resume, &ctl).await,
            };
            match res {
                // Couldn't reach the other computer: still interrupted.
                Err(e) if resuming && is_unreachable(&e) => {
                    self.set_interrupted(&tid, last_reason, e);
                    if let Some(d) = lock(&self.0.discovery).as_ref() {
                        d.refresh(&dev.id);
                    }
                }
                res => {
                    if let Err(e) = &res {
                        last_reason = reason_of(e).unwrap_or(last_reason);
                    }
                    if !self.conclude(&tid, res) || self.0.shutdown.is_cancelled() {
                        break;
                    }
                    delay = t.backoff_first;
                    deadline = Instant::now() + t.auto_resume_for;
                }
            }
            if Instant::now() >= deadline {
                tracing::info!(transfer = %tid, "stopped resuming on its own; Resume can continue it");
                break;
            }
            tokio::select! {
                _ = tokio::time::sleep(delay) => {}
                _ = ctl.wake.notified() => {
                    deadline = Instant::now() + t.auto_resume_for;
                    delay = t.backoff_first;
                }
                _ = ctl.cancel.cancelled() => {
                    self.untrack(&tid);
                    self.cancel_idle(&tid, &dev.id);
                    return;
                }
                _ = self.0.shutdown.cancelled() => break,
            }
            delay = (delay * 2).min(t.backoff_max);
        }
        self.untrack(&tid);
    }

    fn fault_after_chunk(&self, bytes: u64) -> Option<Fault> {
        let mut f = lock(&self.0.fault);
        match *f {
            Some(Fault::DropAfterBytes(b)) | Some(Fault::StallAfterBytes(b)) if bytes >= b => {
                f.take()
            }
            _ => None,
        }
    }

    fn fault_after_file(&self, files: u32) -> Option<Fault> {
        let mut f = lock(&self.0.fault);
        match *f {
            Some(Fault::DropAfterFiles(n)) if files >= n => f.take(),
            _ => None,
        }
    }

    /// One sending session: a fresh offer, or a resume.
    async fn do_send(
        &self,
        tid: &str,
        dev: &DeviceRecord,
        plan: SendPlan<'_>,
        ctl: &Ctl,
    ) -> Result<(), AppError> {
        let token = &ctl.cancel;
        let resuming = matches!(plan, SendPlan::Resume);
        self.set_state(
            tid,
            if resuming {
                TransferState::Resuming
            } else {
                TransferState::Connecting
            },
            false,
            None,
        );
        let who = self.display_name(&dev.id);
        let addrs = self.addresses_of(&dev.id);
        if addrs.is_empty() {
            return Err(AppError::new(
                ErrorCode::PeerDisconnected,
                format!("{who} isn't available right now."),
            ));
        }
        let sess = tokio::select! {
            _ = token.cancelled() => return Err(AppError::cancelled()),
            r = self.connect(&addrs, Purpose::Transfer, &who) => r?,
        };
        // The pin: whoever answered must hold the paired device's key.
        if sess.peer_id != dev.id {
            return Err(AppError::new(
                ErrorCode::NotPaired,
                format!("The computer answering at {who}'s address isn't the one you paired with, so nothing was sent."),
            ));
        }
        let mut link = self.open_link(sess, &who);
        self.set_kill(tid, link.kill.clone());

        let files: Vec<SendFile>;
        let skip: HashSet<u32>;
        let mut done: HashSet<u32> = HashSet::new();
        let mut resume_at: Option<(u32, u64, blake3::Hasher)> = None;
        match plan {
            SendPlan::Fresh(sel) => {
                files = sel.files.iter().map(SendFile::from).collect();
                let file_count = files.len();
                let offer = Offer {
                    transfer_id: tid.to_string(),
                    title: sel.title(),
                    items: sel
                        .items
                        .iter()
                        .map(|i| WireItem {
                            name: i.name.clone(),
                            is_folder: i.is_folder,
                            file_count: i.file_count,
                            size_bytes: i.size_bytes,
                        })
                        .collect(),
                    files: files
                        .iter()
                        .enumerate()
                        .map(|(i, f)| WireFile {
                            id: i as u32,
                            rel_path: f.rel.clone(),
                            size_bytes: f.size,
                        })
                        .collect(),
                };
                // Too big for one frame: in parts, which needs protocol 3.
                let split_at = self.0.offer_split_at.load(Ordering::SeqCst);
                let msgs = if encoded_len(&offer).is_some_and(|n| n <= split_at) {
                    vec![Msg::Offer(offer)]
                } else {
                    split_offer(offer, OFFER_PART_BYTES.min(split_at))
                };
                if msgs.len() > 1 && link.protocol < PROTOCOL_PARTS {
                    return Err(AppError::new(
                        ErrorCode::ProtocolMismatch,
                        format!("{who} runs an older FilePorter that can't receive {file_count} files at once. Update FilePorter on {who}, or send fewer files at a time."),
                    ));
                }
                for m in &msgs {
                    link.put(m).await?;
                }
                self.set_state(tid, TransferState::AwaitingApproval, false, None);
                match link.next(token).await? {
                    Msg::OfferReply { accept: true } => {}
                    Msg::OfferReply { accept: false } => {
                        return Err(AppError::new(
                            ErrorCode::TransferDeclined,
                            format!("{who} declined the transfer."),
                        ))
                    }
                    _ => return Err(mismatch()),
                }
                // Accepted: from here on the transfer can be resumed.
                if link.v2 {
                    self.save_send_manifest(tid, &files);
                }
                skip = match link.next(token).await? {
                    Msg::Plan { skip } => skip.into_iter().collect(),
                    _ => return Err(mismatch()),
                };
            }
            SendPlan::Resume => {
                if !link.v2 {
                    return Err(too_old(&who));
                }
                files = self
                    .0
                    .store
                    .resume_get(tid)?
                    .filter(|r| r.role == ResumeRole::Sender)
                    .and_then(|r| serde_json::from_str::<SendManifest>(&r.manifest).ok())
                    .map(|m| m.files)
                    .ok_or_else(cant_resume)?;
                link.put(&Msg::Resume {
                    transfer_id: tid.to_string(),
                })
                .await?;
                let current;
                (skip, done, current) = match link.next(token).await? {
                    Msg::ResumeState {
                        skip,
                        done,
                        current,
                    } => (
                        skip.into_iter().collect(),
                        done.into_iter().collect(),
                        current,
                    ),
                    _ => return Err(mismatch()),
                };
                // Check the receiver's partial file against ours.
                if let Some(p) = current {
                    let usable = files.get(p.id as usize).filter(|f| {
                        !skip.contains(&p.id)
                            && !done.contains(&p.id)
                            && p.offset <= f.size
                            && f.unchanged()
                    });
                    if let Some(f) = usable {
                        match hash_prefix(f.abs.clone(), p.offset).await {
                            Ok(h) if h.finalize().as_bytes() == &p.blake3 => {
                                resume_at = Some((p.id, p.offset, h));
                            }
                            _ => tracing::info!(
                                file = p.id,
                                "the partial file doesn't match; that file starts over"
                            ),
                        }
                    }
                }
            }
        }
        self.set_state(tid, TransferState::Transferring, false, None);

        let planned: Vec<(u32, &SendFile)> = files
            .iter()
            .enumerate()
            .map(|(i, f)| (i as u32, f))
            .filter(|(i, _)| !skip.contains(i))
            .collect();
        let mut prog = Progress::new(
            tid,
            &dev.id,
            planned.iter().map(|(_, f)| f.size).sum(),
            planned.len() as u32,
        );
        if resuming {
            let already: Vec<&SendFile> = planned
                .iter()
                .filter(|(i, _)| done.contains(i))
                .map(|(_, f)| *f)
                .collect();
            let offset = resume_at.as_ref().map_or(0, |r| r.1);
            prog.resume_from(
                already.iter().map(|f| f.size).sum::<u64>() + offset,
                already.len() as u32,
            );
            prog.emit_now(self);
        }
        // Files that couldn't be sent as offered, and why.
        let mut problems: Vec<(u32, FileProblem)> = Vec::new();
        let mut buf = vec![0u8; CHUNK];
        let mut limiter = Limiter::new();
        let (mut session_bytes, mut session_files) = (0u64, 0u32);

        for (id, f) in planned.iter().filter(|(i, _)| !done.contains(i)) {
            let id = *id;
            link.check()?;
            if token.is_cancelled() {
                let _ = link.wr.send(&Msg::Cancel).await;
                return Err(AppError::cancelled());
            }
            let resume = resume_at.take_if(|r| r.0 == id);
            let offset = resume.as_ref().map_or(0, |r| r.1);
            // Checked again right before sending: only exactly what the
            // receiver approved can be sent.
            let mut opened = open_for_send(&f.abs, f.size).await;
            let seek_failed = match &mut opened {
                Ok((file, _)) if offset > 0 => {
                    file.seek(std::io::SeekFrom::Start(offset)).await.is_err()
                }
                _ => false,
            };
            if seek_failed {
                opened = Err(FileProblem::Unreadable);
            }
            let (mut file, mtime) = match opened {
                Ok(x) => x,
                Err(problem) => {
                    tracing::warn!(file = id, ?problem, "file can't be sent as offered");
                    problems.push((id, problem));
                    link.put_or_why(&link.problem_before(id, problem)).await?;
                    prog.add(self, f.size - offset, &f.rel);
                    prog.file_done(self);
                    continue;
                }
            };
            let mut hasher = match resume {
                Some((_, offset, h)) => {
                    link.put_or_why(&Msg::FileResume { id, offset }).await?;
                    h
                }
                None => {
                    link.put_or_why(&Msg::FileStart { id }).await?;
                    blake3::Hasher::new()
                }
            };
            let mut left = f.size - offset;
            let mut problem = None;
            while left > 0 {
                let want = usize::try_from(left).unwrap_or(CHUNK).min(CHUNK);
                let n = match file.read(&mut buf[..want]).await {
                    // Shorter than when it was offered.
                    Ok(0) => {
                        problem = Some(FileProblem::Changed);
                        break;
                    }
                    Ok(n) => n,
                    Err(e) => {
                        tracing::warn!(error = %e, "file to send couldn't be read");
                        problem = Some(problem_of(&e));
                        break;
                    }
                };
                left -= n as u64;
                hasher.update(&buf[..n]);
                let kbps = self.0.bandwidth_kbps.load(Ordering::Relaxed);
                tokio::select! {
                    _ = limiter.take(n, kbps) => {}
                    _ = token.cancelled() => {}
                }
                link.put_or_why(&Msg::Chunk(buf[..n].to_vec())).await?;
                prog.add(self, n as u64, &f.rel);
                session_bytes += n as u64;
                match self.fault_after_chunk(session_bytes) {
                    Some(Fault::StallAfterBytes(_)) => return Err(link.stall(token).await),
                    Some(_) => return Err(link.cut()),
                    None => {}
                }
                if token.is_cancelled() {
                    let _ = link.wr.send(&Msg::Cancel).await;
                    return Err(AppError::cancelled());
                }
                link.check()?;
            }
            // Growing (a log, a download) or saved over while it was read:
            // what was sent may be a mix of old and new.
            if problem.is_none() && changed_since_open(&file, f.size, mtime).await {
                problem = Some(FileProblem::Changed);
            }
            match problem {
                None => {
                    let hash = *hasher.finalize().as_bytes();
                    link.put_or_why(&Msg::FileEnd { blake3: hash }).await?;
                }
                Some(p) => {
                    tracing::warn!(file = id, problem = ?p, "file changed or failed while being sent");
                    problems.push((id, p));
                    link.put_or_why(&link.problem_during(id, p)).await?;
                    prog.add(self, left, &f.rel);
                }
            }
            prog.file_done(self);
            session_files += 1;
            if self.fault_after_file(session_files).is_some() {
                return Err(link.cut());
            }
        }
        link.put_or_why(&Msg::AllSent).await?;
        prog.emit_now(self);
        self.set_state(tid, TransferState::Verifying, false, None);

        let failed = match link.next(token).await? {
            Msg::Done { failed } => failed,
            _ => return Err(mismatch()),
        };
        link.wr.shutdown().await;
        let mut outcome = Outcomes::new(planned.len());
        let rel_of = |id: u32| {
            files
                .get(id as usize)
                .map(|f| f.rel.clone())
                .unwrap_or_default()
        };
        for (id, p) in &problems {
            outcome.add(rel_of(*id), Why::from(*p));
        }
        for id in failed {
            if !problems.iter().any(|(p, _)| *p == id) {
                outcome.add(rel_of(id), Why::Corrupt);
            }
        }
        match outcome.error(None) {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }

    fn save_send_manifest(&self, tid: &str, files: &[SendFile]) {
        let manifest = SendManifest {
            files: files.to_vec(),
        };
        let Ok(json) = serde_json::to_string(&manifest) else {
            tracing::warn!("file list can't be saved; this transfer won't resume");
            return;
        };
        let now = time::now();
        if let Err(e) = self.0.store.resume_put(&ResumeRecord {
            transfer_id: tid.to_string(),
            role: ResumeRole::Sender,
            manifest: json,
            current_file: None,
            current_offset: 0,
            approved_at: None,
            updated_at: now,
        }) {
            tracing::warn!(error = %e, "resume data not saved");
        }
    }

    // ------------------------------------------------------------- receiving

    /// Accept an incoming transfer into `dest` (a granted folder or Downloads).
    /// Refused with `E_DISK_FULL` (the transfer keeps waiting) if `dest`
    /// lacks the space; a resumed transfer always uses its original folder.
    pub fn transfer_accept(&self, tid: &str, dest: PathBuf) -> Result<(), AppError> {
        let mut approvals = lock(&self.0.approvals);
        let a = approvals.remove(tid).ok_or_else(|| {
            AppError::not_found("This transfer is no longer waiting for an answer.")
        })?;
        let check = a.fixed_dest.clone().unwrap_or_else(|| dest.clone());
        let free_fn = lock(&self.0.free_space).clone();
        if let Some(free) = free_fn(&check) {
            if free < a.needed {
                let needed = a.needed;
                approvals.insert(tid.to_string(), a);
                return Err(AppError::new(
                    ErrorCode::DiskFull,
                    format!(
                        "There isn't enough free space for this transfer: it needs {} and {} is free. Free up space or choose another folder.",
                        crate::sys::human_bytes(needed),
                        crate::sys::human_bytes(free)
                    ),
                )
                .with_details(serde_json::json!({ "neededBytes": needed, "freeBytes": free })));
            }
        }
        let _ = a.tx.send(Decision::Accept(dest));
        Ok(())
    }

    /// Idempotent.
    pub fn transfer_decline(&self, tid: &str) {
        if let Some(a) = lock(&self.0.approvals).remove(tid) {
            let _ = a.tx.send(Decision::Decline);
        }
    }

    pub fn resolve_conflict(
        &self,
        tid: &str,
        item_id: &str,
        choice: ConflictPolicy,
        apply_to_all: bool,
    ) -> Result<(), AppError> {
        let tx = lock(&self.0.conflicts)
            .remove(&(tid.to_string(), item_id.to_string()))
            .ok_or_else(|| AppError::not_found("This conflict was already answered."))?;
        let _ = tx.send((choice, apply_to_all));
        Ok(())
    }

    pub fn downloads_dir(&self) -> &Path {
        &self.0.downloads_dir
    }

    /// An incoming transfer connection: what follows depends on the first
    /// message.
    async fn run_receive(&self, sess: Session, dev: DeviceRecord) {
        let who = self.display_name(&dev.id);
        let mut link = self.open_link(sess, &who);
        let first = timeout(HANDSHAKE_TIMEOUT, link.msgs.recv()).await;
        match first {
            Ok(Some(Ok(Msg::Offer(o)))) => self.receive_offer(link, dev, o).await,
            Ok(Some(Ok(Msg::OfferPart { items, files }))) if link.protocol >= PROTOCOL_PARTS => {
                match join_offer(&mut link, items, files).await {
                    Some(o) => self.receive_offer(link, dev, o).await,
                    None => {
                        let e = AppError::invalid_input(
                            "The transfer request was malformed, so it was refused.",
                        );
                        let _ = link.wr.send(&reject_msg(&e)).await;
                        link.linger().await;
                    }
                }
            }
            Ok(Some(Ok(Msg::Resume { transfer_id }))) if link.v2 => {
                self.receive_resume(link, dev, transfer_id).await
            }
            Ok(Some(Ok(Msg::Forget { transfer_id }))) if link.v2 => {
                self.on_forget(&dev, &transfer_id, &who)
            }
            Ok(Some(Ok(Msg::ResumeRequest { transfer_id }))) if link.v2 => {
                let reply = match self.resume_sent(&transfer_id, Some(&dev.id)) {
                    Ok(()) => Msg::OfferReply { accept: true },
                    Err(e) => reject_msg(&e),
                };
                let _ = link.wr.send(&reply).await;
                link.wr.shutdown().await;
            }
            _ => {}
        }
    }

    async fn receive_offer(&self, mut link: Link, dev: DeviceRecord, offer: Offer) {
        let offer = Arc::new(offer);
        let checked = {
            let (offer, store) = (offer.clone(), self.0.store.clone());
            tokio::task::spawn_blocking(move || {
                let files = validate_offer(&offer)?;
                match store.transfer_get(&offer.transfer_id) {
                    Ok(None) => Ok(files),
                    _ => Err(()),
                }
            })
            .await
            .unwrap_or(Err(()))
        };
        let files = match checked {
            Ok(f) => f,
            _ => {
                let e = AppError::invalid_input(
                    "The transfer request was malformed, so it was refused.",
                );
                let _ = link.wr.send(&reject_msg(&e)).await;
                return;
            }
        };
        let who = link.who.clone();
        let tid = offer.transfer_id.clone();
        let total: u64 = offer
            .files
            .iter()
            .map(|f| f.size_bytes)
            .fold(0, u64::saturating_add);
        let items: Vec<TransferItemSummary> = offer
            .items
            .iter()
            .map(|i| TransferItemSummary {
                name: clean_name(&i.name),
                is_folder: i.is_folder,
                file_count: i.file_count,
                size_bytes: i.size_bytes,
            })
            .collect();
        if let Err(e) = self.0.store.transfer_insert(&TransferSummary {
            transfer_id: tid.clone(),
            direction: TransferDirection::Received,
            device_id: dev.id.clone(),
            device_name: who.clone(),
            title: crate::selection::title_of(&items),
            file_count: offer.files.len() as u32,
            total_bytes: total,
            state: TransferState::AwaitingApproval,
            verified: false,
            started_at: time::now(),
            finished_at: None,
            error: None,
            reason: None,
        }) {
            tracing::error!(error = %e, "incoming transfer not recorded");
            return;
        }
        let ctl = self.track(&tid);
        self.set_kill(&tid, link.kill.clone());
        let res = self
            .receive_new(
                &tid,
                &dev,
                &offer,
                items,
                total,
                files,
                &mut link,
                &ctl.cancel,
            )
            .await;
        self.end_receive(&tid, &mut link, res).await;
    }

    async fn end_receive(&self, tid: &str, link: &mut Link, res: Result<(), Fail>) {
        let res = match res {
            Ok(()) => Ok(()),
            Err(Fail(e, tell_peer)) => {
                if tell_peer {
                    let m = if e.code == ErrorCode::Cancelled {
                        Msg::Cancel
                    } else {
                        reject_msg(&e)
                    };
                    let _ = link.wr.send(&m).await;
                    link.linger().await;
                }
                Err(e)
            }
        };
        link.wr.shutdown().await;
        self.conclude(tid, res);
        self.untrack(tid);
    }

    /// Show the incoming card and wait for the user. `None` = declined.
    #[allow(clippy::too_many_arguments)]
    async fn ask_approval(
        &self,
        tid: &str,
        dev: &DeviceRecord,
        items: Vec<TransferItemSummary>,
        file_count: u32,
        total: u64,
        needed: u64,
        fixed_dest: Option<PathBuf>,
        link: &mut Link,
        token: &CancellationToken,
    ) -> Result<Option<PathBuf>, Fail> {
        let device = self.device(&dev.id).unwrap_or_else(|| Device {
            device_id: dev.id.clone(),
            name: link.who.clone(),
            os: dev.os,
            os_version: dev.os_version.clone(),
            state: DeviceState::Trusted,
            address: None,
            last_seen_at: dev.last_seen_at.clone(),
            fingerprint: dev.fingerprint.clone(),
        });
        let (tx, rx) = oneshot::channel();
        let default_dest = fixed_dest.clone().unwrap_or_else(|| self.default_dest());
        lock(&self.0.approvals).insert(
            tid.to_string(),
            Approval {
                tx,
                needed,
                fixed_dest,
            },
        );
        self.emit(
            ev::TRANSFER_INCOMING,
            &TransferIncoming {
                transfer_id: tid.to_string(),
                device,
                items,
                file_count,
                total_bytes: total,
                default_dest: default_dest.to_string_lossy().into_owned(),
            },
        );
        let decision = tokio::select! {
            d = rx => d.unwrap_or(Decision::Decline),
            _ = token.cancelled() => Decision::Decline,
            _ = tokio::time::sleep(APPROVAL_TTL) => Decision::Decline,
            m = link.msgs.recv() => {
                lock(&self.0.approvals).remove(tid);
                return Err(Fail(link.peer(m).err().unwrap_or_else(mismatch), false));
            }
        };
        lock(&self.0.approvals).remove(tid);
        Ok(match decision {
            Decision::Accept(d) => Some(d),
            Decision::Decline => None,
        })
    }

    #[allow(clippy::too_many_arguments)]
    async fn receive_new(
        &self,
        tid: &str,
        dev: &DeviceRecord,
        offer: &Offer,
        items: Vec<TransferItemSummary>,
        total: u64,
        files: Vec<PathBuf>,
        link: &mut Link,
        token: &CancellationToken,
    ) -> Result<(), Fail> {
        let file_count = offer.files.len() as u32;
        let decided = self
            .ask_approval(
                tid,
                dev,
                items.clone(),
                file_count,
                total,
                total,
                None,
                link,
                token,
            )
            .await?;
        let Some(dest) = decided else {
            let _ = link.wr.send(&Msg::OfferReply { accept: false }).await;
            return Err(Fail(
                AppError::new(ErrorCode::TransferDeclined, "You declined this transfer."),
                false,
            ));
        };
        let io = |e: std::io::Error| Fail(AppError::from_io(&e), true);
        tokio::fs::create_dir_all(&dest).await.map_err(io)?;
        let dest = {
            let d = dest.clone();
            tokio::task::spawn_blocking(move || fp_fs::paths::canonicalize(d))
                .await
                .map_err(|e| io(std::io::Error::other(e)))?
                .map_err(io)?
        };
        link.put(&Msg::OfferReply { accept: true })
            .await
            .map_err(|e| Fail(e, false))?;

        // Conflicts are settled before any data moves. Files already there
        // are found in one pass off the async threads, by NFC name.
        let existing: Vec<(usize, Existing)> = {
            let (dest, rels) = (dest.clone(), files.clone());
            tokio::task::spawn_blocking(move || {
                let mut names = ExistingNames::default();
                rels.iter()
                    .enumerate()
                    .filter_map(|(i, rel)| {
                        let found = names.find(&dest.join(rel))?;
                        let m = std::fs::symlink_metadata(found).ok()?;
                        Some((
                            i,
                            Existing {
                                len: m.len(),
                                modified: m.modified().ok(),
                                is_dir: m.is_dir(),
                            },
                        ))
                    })
                    .collect()
            })
            .await
            .unwrap_or_default()
        };
        let mut choices: HashMap<u32, ConflictPolicy> = HashMap::new();
        let mut skip = Vec::new();
        let mut for_all: Option<ConflictPolicy> = None;
        for (i, meta) in existing {
            let f = &offer.files[i];
            let choice = match for_all {
                Some(c) => c,
                None => {
                    let item_id = format!("item-{}", f.id);
                    let key = (tid.to_string(), item_id.clone());
                    let (ctx, crx) = oneshot::channel();
                    lock(&self.0.conflicts).insert(key.clone(), ctx);
                    self.emit(
                        ev::TRANSFER_CONFLICT,
                        &TransferConflict {
                            transfer_id: tid.to_string(),
                            item_id,
                            name: f.rel_path.clone(),
                            incoming_size_bytes: f.size_bytes,
                            existing_size_bytes: meta.len,
                            existing_modified_at: meta.modified.map(time::to_rfc3339),
                        },
                    );
                    let answer = tokio::select! {
                        r = crx => r.ok(),
                        _ = token.cancelled() => None,
                        m = link.msgs.recv() => {
                            lock(&self.0.conflicts).remove(&key);
                            return Err(Fail(link.peer(m).err().unwrap_or_else(mismatch), false));
                        }
                    };
                    lock(&self.0.conflicts).remove(&key);
                    let Some((c, all)) = answer else {
                        return Err(Fail(AppError::cancelled(), true));
                    };
                    if all {
                        for_all = Some(c);
                    }
                    c
                }
            };
            match choice {
                ConflictPolicy::Skip => skip.push(f.id),
                // A folder in the way can't be replaced by a file.
                ConflictPolicy::Replace if meta.is_dir => {
                    choices.insert(f.id, ConflictPolicy::KeepBoth);
                }
                c => {
                    choices.insert(f.id, c);
                }
            }
        }
        link.put(&Msg::Plan { skip: skip.clone() })
            .await
            .map_err(|e| Fail(e, false))?;

        let plan = RecvPlan {
            dest,
            items,
            files: offer.files.clone(),
            rels: files,
            skip: skip.into_iter().collect(),
            choices: choices.into_iter().collect(),
        };
        // Protocol 2: keep what's needed to resume after a drop.
        let resumable = link.v2 && self.save_recv_manifest(tid, &plan);
        self.set_state(tid, TransferState::Transferring, false, None);
        self.receive_files(
            tid,
            &dev.id,
            link,
            &plan,
            token,
            resumable,
            &HashSet::new(),
            None,
        )
        .await
    }

    fn save_recv_manifest(&self, tid: &str, plan: &RecvPlan) -> bool {
        let Ok(json) = serde_json::to_string(plan) else {
            tracing::warn!("transfer plan can't be saved; this transfer won't resume");
            return false;
        };
        let now = time::now();
        let saved = self.0.store.resume_put(&ResumeRecord {
            transfer_id: tid.to_string(),
            role: ResumeRole::Receiver,
            manifest: json,
            current_file: None,
            current_offset: 0,
            approved_at: Some(now.clone()),
            updated_at: now,
        });
        if let Err(e) = &saved {
            tracing::warn!(error = %e, "resume data not saved");
        }
        saved.is_ok()
    }

    /// If a session for this transfer is still open (it hasn't noticed the
    /// drop yet), cut it and wait for it to wind down.
    async fn take_over(&self, tid: &str) -> bool {
        if let Some(r) = lock(&self.0.running).get(tid) {
            r.kill.cancel();
        }
        for _ in 0..500 {
            if !self.is_running(tid) {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        false
    }

    async fn receive_resume(&self, mut link: Link, dev: DeviceRecord, tid: String) {
        let ok = matches!(self.0.store.transfer_get(&tid), Ok(Some(t))
            if t.direction == TransferDirection::Received && t.device_id == dev.id && !is_terminal(t.state));
        let rec = self
            .0
            .store
            .resume_get(&tid)
            .ok()
            .flatten()
            .filter(|r| r.role == ResumeRole::Receiver && ok);
        let plan = rec
            .as_ref()
            .and_then(|r| serde_json::from_str::<RecvPlan>(&r.manifest).ok());
        let (Some(_), Some(plan)) = (rec, plan) else {
            let _ = link.wr.send(&reject_msg(&cant_resume())).await;
            link.linger().await;
            return;
        };
        if !self.take_over(&tid).await {
            let e = AppError::new(ErrorCode::PeerDisconnected, "Still busy; try again.");
            let _ = link.wr.send(&reject_msg(&e)).await;
            return;
        }
        // Read again: the session just taken over recorded where it stopped.
        let rec = match self.0.store.resume_get(&tid) {
            Ok(Some(r)) => r,
            _ => {
                let _ = link.wr.send(&reject_msg(&cant_resume())).await;
                return;
            }
        };
        let ctl = self.track(&tid);
        self.set_kill(&tid, link.kill.clone());
        let res = self
            .resume_inner(&tid, &dev, &mut link, &plan, &rec, &ctl.cancel)
            .await;
        self.end_receive(&tid, &mut link, res).await;
    }

    async fn resume_inner(
        &self,
        tid: &str,
        dev: &DeviceRecord,
        link: &mut Link,
        plan: &RecvPlan,
        rec: &ResumeRecord,
        token: &CancellationToken,
    ) -> Result<(), Fail> {
        self.set_state(tid, TransferState::Resuming, false, None);
        let done: HashSet<u32> = self
            .0
            .store
            .resume_done(tid)
            .map_err(|e| Fail(e.into(), true))?
            .into_iter()
            .collect();
        let remaining: u64 = plan
            .files
            .iter()
            .filter(|f| !plan.skip.contains(&f.id) && !done.contains(&f.id))
            .map(|f| f.size_bytes)
            .sum();

        // Approved long ago: ask again.
        let reapprove = self.tuning().reapprove_after;
        let fresh = rec
            .approved_at
            .as_deref()
            .and_then(time::parse)
            .is_some_and(|at| at.elapsed().unwrap_or_default() < reapprove);
        if !fresh {
            let total = plan.files.iter().map(|f| f.size_bytes).sum();
            let decided = self
                .ask_approval(
                    tid,
                    dev,
                    plan.items.clone(),
                    plan.files.len() as u32,
                    total,
                    remaining,
                    Some(plan.dest.clone()),
                    link,
                    token,
                )
                .await?;
            if decided.is_none() {
                return Err(Fail(
                    AppError::new(ErrorCode::TransferDeclined, "You declined this transfer."),
                    true,
                ));
            }
            let _ = self.0.store.resume_set_approved(tid, &time::now());
            self.set_state(tid, TransferState::Resuming, false, None);
        }

        let pending = prepare_partial(plan, rec, &done).await;
        let mut done_sorted: Vec<u32> = done.iter().copied().collect();
        done_sorted.sort_unstable();
        let state = Msg::ResumeState {
            skip: plan.skip.iter().copied().collect(),
            done: done_sorted,
            current: pending.as_ref().map(|p| ResumePoint {
                id: p.id,
                offset: p.offset,
                blake3: *p.hasher.finalize().as_bytes(),
            }),
        };
        link.put(&state).await.map_err(|e| Fail(e, false))?;
        self.set_state(tid, TransferState::Transferring, false, None);
        self.receive_files(tid, &dev.id, link, plan, token, true, &done, pending)
            .await
    }

    /// Make every file in `batch` durable with one flush, then put each in
    /// place, waiting for it to finish. See [`commit_batch`] for what this
    /// does; this synchronous wrapper is for the points where nothing else
    /// is happening concurrently anyway (the last batch of a transfer).
    async fn commit(
        &self,
        batch: &mut Batch,
        choices: &HashMap<u32, ConflictPolicy>,
        fails: &mut Failures,
        record: Option<&str>,
        (tid, dest): (&str, &Path),
    ) {
        let taken = std::mem::take(batch);
        let out = commit_batch(
            taken,
            choices.clone(),
            record.map(str::to_owned),
            tid.to_string(),
            dest.to_path_buf(),
            self.0.trash.clone(),
            self.0.store.clone(),
        )
        .await;
        batch.names = out.names;
        for id in out.bad {
            fails.add(id, Why::NotSaved);
        }
    }

    /// Start committing `batch` on a background task instead of waiting for
    /// it, so the caller can keep reading the socket while this batch is
    /// flushed, placed and recorded. At most one of these should be
    /// in flight at a time (see [`join_inflight`]): a slow disk then still
    /// applies backpressure (the next batch waits for this one), but a
    /// flush or antivirus scan no longer stalls the network connection
    /// itself the way an inline [`commit`](Self::commit) would.
    fn spawn_commit(
        &self,
        batch: Batch,
        choices: &HashMap<u32, ConflictPolicy>,
        record: Option<&str>,
        (tid, dest): (&str, &Path),
    ) -> tokio::task::JoinHandle<CommitOutcome> {
        tokio::spawn(commit_batch(
            batch,
            choices.clone(),
            record.map(str::to_owned),
            tid.to_string(),
            dest.to_path_buf(),
            self.0.trash.clone(),
            self.0.store.clone(),
        ))
    }

    /// Run a database call on a blocking thread.
    async fn db<T: Send + 'static>(
        &self,
        f: impl FnOnce(&Store) -> T + Send + 'static,
    ) -> Option<T> {
        let store = self.0.store.clone();
        tokio::task::spawn_blocking(move || f(&store)).await.ok()
    }

    /// Flush the current partial file and record its length, so a resume
    /// continues from there.
    async fn keep_partial(&self, tid: &str, cur: &mut Option<Incoming>) {
        let Some(mut c) = cur.take() else { return };
        let ok = c.file.flush().await.is_ok() && c.file.sync_data().await.is_ok();
        drop(c.file);
        let tid = tid.to_string();
        if ok {
            let (id, written) = (c.id, c.written);
            self.db(move |s| s.resume_set_current(&tid, Some(id), written))
                .await;
        } else {
            // SAFE: removes or finalises a partial download (.part) that this transfer created
            let _ = tokio::fs::remove_file(&c.part).await;
            self.db(move |s| s.resume_set_current(&tid, None, 0)).await;
        }
    }

    /// Receive file data until `AllSent`. Shared by new and resumed
    /// transfers; `done_before` files are already in place, and `pending` is
    /// a kept partial file the sender may continue with `FileResume`.
    #[allow(clippy::too_many_arguments)]
    async fn receive_files(
        &self,
        tid: &str,
        device_id: &str,
        link: &mut Link,
        plan: &RecvPlan,
        token: &CancellationToken,
        resumable: bool,
        done_before: &HashSet<u32>,
        mut pending: Option<Pending>,
    ) -> Result<(), Fail> {
        let io = |e: std::io::Error| Fail(AppError::from_io(&e), true);
        let dest = &plan.dest;
        let choices: HashMap<u32, ConflictPolicy> = plan.choices.iter().copied().collect();
        let by_id: HashMap<u32, (&WireFile, &PathBuf)> = plan
            .files
            .iter()
            .zip(&plan.rels)
            .map(|(f, p)| (f.id, (f, p)))
            .collect();
        let skip = &plan.skip;
        let planned: Vec<&WireFile> = plan
            .files
            .iter()
            .filter(|f| !skip.contains(&f.id))
            .collect();
        let mut prog = Progress::new(
            tid,
            device_id,
            planned.iter().map(|f| f.size_bytes).sum(),
            planned.len() as u32,
        );
        if !done_before.is_empty() || pending.is_some() {
            let done: Vec<&&WireFile> = planned
                .iter()
                .filter(|f| done_before.contains(&f.id))
                .collect();
            prog.resume_from(done.iter().map(|f| f.size_bytes).sum(), done.len() as u32);
        }
        let mut fails = Failures::default();
        let mut cur: Option<Incoming> = None;
        let record = resumable.then_some(tid);
        // Verified files waiting for one shared flush to disk before they're
        // put in place (see `commit`).
        let mut batch = Batch::default();
        // A previous batch committing on a background task (see
        // `spawn_commit`/`join_inflight`), so the network keeps being read
        // while it flushes, instead of a slow disk stalling the connection.
        let mut inflight: Option<tokio::task::JoinHandle<CommitOutcome>> = None;
        // Folders already checked to be inside the chosen folder.
        let mut checked: HashSet<PathBuf> = HashSet::new();
        let name_of = |id: u32| {
            by_id
                .get(&id)
                .map(|(f, _)| f.rel_path.clone())
                .unwrap_or_default()
        };

        let outcome: Result<(), Fail> = async {
            loop {
                let m = tokio::select! {
                    _ = token.cancelled() => {
                        discard(&mut cur);
                        return Err(Fail(AppError::cancelled(), true));
                    }
                    m = link.msgs.recv() => m,
                };
                match m {
                    Some(Ok(Msg::FileStart { id })) => {
                        if cur.is_some() {
                            discard(&mut cur);
                            return Err(Fail(mismatch(), true));
                        }
                        let (target, part, expected) =
                            open_target(&by_id, skip, done_before, dest, id, &mut checked).await?;
                        if let Some(p) = pending.take_if(|p| p.id == id) {
                            drop_pending(p).await; // the sender starts this file over
                        }
                        let file = tokio::fs::File::create(&part).await.map_err(io)?;
                        cur = Some(Incoming {
                            id,
                            target,
                            part,
                            file,
                            hasher: blake3::Hasher::new(),
                            written: 0,
                            expected,
                            unsynced: 0,
                        });
                    }
                    Some(Ok(Msg::FileResume { id, offset })) => {
                        let p = pending
                            .take()
                            .filter(|p| p.id == id && p.offset == offset && cur.is_none());
                        let Some(p) = p else {
                            discard(&mut cur);
                            return Err(Fail(mismatch(), true));
                        };
                        let (target, part, expected) =
                            open_target(&by_id, skip, done_before, dest, id, &mut checked).await?;
                        prog.add_resumed(offset);
                        cur = Some(Incoming {
                            id,
                            target,
                            part,
                            file: p.file,
                            hasher: p.hasher,
                            written: offset,
                            expected,
                            unsynced: 0,
                        });
                    }
                    Some(Ok(Msg::Chunk(data))) => {
                        let Some(c) = cur.as_mut() else {
                            return Err(Fail(mismatch(), true));
                        };
                        // Never write more than the user approved.
                        if c.written + data.len() as u64 > c.expected {
                            discard(&mut cur);
                            return Err(Fail(mismatch(), true));
                        }
                        if let Err(e) = c.file.write_all(&data).await {
                            discard(&mut cur);
                            return Err(io(e));
                        }
                        c.hasher.update(&data);
                        c.written += data.len() as u64;
                        c.unsynced += data.len() as u64;
                        if resumable && c.unsynced >= CHECKPOINT_BYTES {
                            c.unsynced = 0;
                            if c.file.flush().await.is_ok() && c.file.sync_data().await.is_ok() {
                                let (t, id, w) = (tid.to_string(), c.id, c.written);
                                self.db(move |s| s.resume_set_current(&t, Some(id), w))
                                    .await;
                            }
                        }
                        let id = c.id;
                        prog.add(self, data.len() as u64, &name_of(id));
                    }
                    Some(Ok(Msg::FileEnd { blake3 })) => {
                        let Some(mut c) = cur.take() else {
                            return Err(Fail(mismatch(), true));
                        };
                        let flushed = match c.file.flush().await {
                            Ok(()) => light_sync(&c.file).await,
                            Err(e) => Err(e),
                        };
                        let ok = flushed.is_ok()
                            && c.written == c.expected
                            && c.hasher.finalize().as_bytes() == &blake3;
                        if ok {
                            batch.bytes += c.written;
                            batch.files.push(Verified {
                                id: c.id,
                                target: c.target,
                                part: c.part,
                                rel: name_of(c.id),
                                size: c.written,
                            });
                            batch.keep(c.file);
                            if batch.files.len() >= BATCH_FILES || batch.bytes >= BATCH_BYTES {
                                // Wait for the previous batch's commit (if
                                // any) so at most one runs at a time, then
                                // let this one run in the background: a
                                // flush or antivirus scan no longer stalls
                                // this loop's socket reads.
                                join_inflight(&mut inflight, &mut batch, &mut fails).await;
                                let taken = std::mem::take(&mut batch);
                                inflight =
                                    Some(self.spawn_commit(taken, &choices, record, (tid, dest)));
                            }
                        } else {
                            drop(c.file);
                            tracing::warn!(file = c.id, "received file failed verification");
                            // SAFE: removes or finalises a partial download (.part) that this transfer created
                            let _ = tokio::fs::remove_file(&c.part).await;
                            fails.add(c.id, Why::Corrupt);
                        }
                        prog.file_done(self);
                    }
                    // The sender couldn't send this file (protocol 1 and 2:
                    // before starting it; 3: also part-way through).
                    Some(Ok(Msg::FileFailed { id })) | Some(Ok(Msg::FileProblem { id, .. }))
                        if by_id.contains_key(&id) =>
                    {
                        let why = match m {
                            Some(Ok(Msg::FileProblem { problem, .. })) => Why::from(problem),
                            _ => Why::Unreadable,
                        };
                        let size = by_id.get(&id).map_or(0, |(f, _)| f.size_bytes);
                        let left = match cur.as_ref() {
                            Some(c) if c.id == id => c.expected - c.written,
                            Some(_) => {
                                discard(&mut cur);
                                return Err(Fail(mismatch(), true));
                            }
                            None => size,
                        };
                        discard(&mut cur);
                        if let Some(p) = pending.take_if(|p| p.id == id) {
                            drop_pending(p).await;
                        }
                        fails.add(id, why);
                        prog.add(self, left, &name_of(id));
                        prog.file_done(self);
                    }
                    Some(Ok(Msg::AllSent)) => {
                        if cur.is_some() {
                            discard(&mut cur);
                            return Err(Fail(mismatch(), true));
                        }
                        // Nothing is reported done until every batch,
                        // including any still committing in the background,
                        // has actually reached the disk.
                        join_inflight(&mut inflight, &mut batch, &mut fails).await;
                        self.commit(&mut batch, &choices, &mut fails, record, (tid, dest))
                            .await;
                        self.set_state(tid, TransferState::Verifying, false, None);
                        link.put(&Msg::Done {
                            failed: fails.ids.clone(),
                        })
                        .await
                        .map_err(|e| Fail(e, false))?;
                        prog.emit_now(self);
                        break;
                    }
                    other => {
                        let ended = matches!(
                            other,
                            Some(Ok(Msg::Cancel))
                                | Some(Ok(Msg::Reject { .. }))
                                | None
                                | Some(Err(_))
                        );
                        if !ended {
                            discard(&mut cur);
                            return Err(Fail(mismatch(), true));
                        }
                        let e = link.peer(other).err().unwrap_or_else(|| link.lost(None));
                        // A drop keeps the partial file for resume; anything
                        // else (the sender cancelled, an error) removes it.
                        if resumable && reason_of(&e).is_some() {
                            self.keep_partial(tid, &mut cur).await;
                        } else {
                            discard(&mut cur);
                        }
                        return Err(Fail(e, false));
                    }
                }
            }
            Ok(())
        }
        .await;
        // Files already verified are kept even if the transfer then stopped,
        // as they were before batching.
        join_inflight(&mut inflight, &mut batch, &mut fails).await;
        self.commit(&mut batch, &choices, &mut fails, record, (tid, dest))
            .await;
        outcome?;
        let mut outcomes = Outcomes::new(planned.len());
        for id in &fails.ids {
            let why = fails.why.get(id).copied().unwrap_or(Why::Corrupt);
            outcomes.add(name_of(*id), why);
        }
        match outcomes.error(Some(&link.who)) {
            None => Ok(()),
            Some(e) => Err(Fail(e, false)),
        }
    }
}

/// Where file `id` goes, its partial file and its size, checked to stay
/// inside the chosen folder. Each folder is created and checked once.
async fn open_target(
    by_id: &HashMap<u32, (&WireFile, &PathBuf)>,
    skip: &HashSet<u32>,
    done_before: &HashSet<u32>,
    dest: &Path,
    id: u32,
    checked: &mut HashSet<PathBuf>,
) -> Result<(PathBuf, PathBuf, u64), Fail> {
    let Some((wf, rel)) = by_id
        .get(&id)
        .filter(|_| !skip.contains(&id) && !done_before.contains(&id))
    else {
        return Err(Fail(mismatch(), true));
    };
    let target = dest.join(rel);
    let parent = target.parent().unwrap_or(dest).to_path_buf();
    if !checked.contains(&parent) {
        tokio::fs::create_dir_all(&parent)
            .await
            .map_err(|e| Fail(AppError::from_io(&e), true))?;
        // Never write outside the chosen folder, even through a symlinked
        // folder that was already there.
        let (p, d) = (parent.clone(), dest.to_path_buf());
        let inside = tokio::task::spawn_blocking(move || {
            fp_fs::paths::canonicalize(&p).is_ok_and(|c| fp_fs::paths::is_within(&c, &d))
        })
        .await
        .unwrap_or(false);
        if !inside {
            return Err(Fail(AppError::new(ErrorCode::PathNotAllowed, "A file in this transfer would have been saved outside the folder you chose, so the transfer was stopped."), true));
        }
        checked.insert(parent);
    }
    let part = part_path(&target);
    Ok((target, part, wf.size_bytes))
}

/// Delete a kept partial file the sender won't continue.
async fn drop_pending(p: Pending) {
    drop(p.file);
    // SAFE: removes or finalises a partial download (.part) that this transfer created
    let _ = tokio::fs::remove_file(&p.part).await;
}

/// Put a verified file in place. Replace sends the existing file to the
/// Trash first (keeping both if that fails); otherwise an existing file,
/// found by NFC name, means "name (n)". The rename is retried for about a
/// second while antivirus or the indexer holds the new file (Windows).
fn place(
    v: &Verified,
    choice: Option<ConflictPolicy>,
    trash: &Trash,
    names: &mut ExistingNames,
) -> std::io::Result<PathBuf> {
    let existing = names.find(&v.target);
    let trashed = match &existing {
        Some(e) if choice == Some(ConflictPolicy::Replace) && !e.is_dir() => match trash.put(e) {
            Ok(()) => true,
            Err(err) => {
                tracing::warn!(error = %err, "couldn't move the replaced file to the Trash; keeping both");
                false
            }
        },
        _ => false,
    };
    let final_path = if existing.is_some() && !trashed {
        keep_both_in(&v.target, names, NameLimit::HOST)
    } else {
        v.target.clone()
    };
    retry_io(
        // SAFE: removes or finalises a partial download (.part) that this transfer created
        || std::fs::rename(&v.part, &final_path),
        is_transient_lock,
        &RENAME_WAITS,
    )?;
    Ok(final_path)
}

/// `path` relative to `dest`, '/'-separated.
fn local_rel(path: &Path, dest: &Path) -> Option<String> {
    let rel = path.strip_prefix(dest).ok()?;
    let parts: Vec<String> = rel
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect();
    (!parts.is_empty()).then(|| parts.join("/"))
}

/// Join an offer sent in parts (protocol 3): `OfferPart`s, then the `Offer`.
/// `None` if it's too big or malformed.
async fn join_offer(
    link: &mut Link,
    mut items: Vec<WireItem>,
    mut files: Vec<WireFile>,
) -> Option<Offer> {
    let size = |items: &[WireItem], files: &[WireFile]| -> usize {
        items.iter().map(|i| i.name.len() + 16).sum::<usize>()
            + files.iter().map(|f| f.rel_path.len() + 16).sum::<usize>()
    };
    let mut bytes = size(&items, &files);
    loop {
        if bytes > MAX_OFFER_BYTES || files.len() > MAX_FILES || items.len() > MAX_FILES {
            tracing::warn!(files = files.len(), "offer too big; refused");
            return None;
        }
        match timeout(HANDSHAKE_TIMEOUT, link.msgs.recv()).await {
            Ok(Some(Ok(Msg::OfferPart {
                items: more_items,
                files: more_files,
            }))) => {
                bytes += size(&more_items, &more_files);
                items.extend(more_items);
                files.extend(more_files);
            }
            Ok(Some(Ok(Msg::Offer(mut o)))) => {
                bytes += size(&o.items, &o.files);
                if bytes > MAX_OFFER_BYTES
                    || files.len() + o.files.len() > MAX_FILES
                    || items.len() + o.items.len() > MAX_FILES
                {
                    return None;
                }
                items.append(&mut o.items);
                files.append(&mut o.files);
                o.items = items;
                o.files = files;
                return Some(o);
            }
            _ => return None,
        }
    }
}

/// Files that didn't make it on the receiving side, and why.
#[derive(Default)]
struct Failures {
    ids: Vec<u32>,
    why: HashMap<u32, Why>,
}

impl Failures {
    fn add(&mut self, id: u32, why: Why) {
        if self.why.insert(id, why).is_none() {
            self.ids.push(id);
        }
    }
}

/// A file already in the destination, for the conflict question.
struct Existing {
    len: u64,
    modified: Option<SystemTime>,
    is_dir: bool,
}

// ------------------------------------------------------------ connections

/// The write half of a transfer connection, shared with the heartbeat.
#[derive(Clone)]
struct Writer(Arc<tokio::sync::Mutex<WriteHalf<Stream>>>);

impl Writer {
    async fn send(&self, m: &Msg) -> Result<(), WireError> {
        let mut w = self.0.lock().await;
        write_msg(&mut *w, m).await
    }

    async fn shutdown(&self) {
        let _ = self.0.lock().await.shutdown().await;
    }
}

/// An open transfer connection.
struct Link {
    wr: Writer,
    msgs: Rx,
    /// Protocol 2: heartbeat and resume.
    v2: bool,
    /// Protocol version agreed on.
    protocol: u32,
    who: String,
    /// Set when this side cut the connection itself, and why.
    forced: Arc<Mutex<Option<InterruptReason>>>,
    /// Notices this computer sleeping during the session.
    sleep: Arc<SleepWatch>,
    /// Test fault: stop pinging.
    stalled: Arc<AtomicBool>,
    killer: Option<Arc<std::net::TcpStream>>,
    /// Cancel to cut the connection (as a drop).
    kill: CancellationToken,
    /// Ends the heartbeat and watcher when the link goes away.
    stop: CancellationToken,
}

impl Drop for Link {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}

impl Link {
    fn reason(&self, e: Option<&WireError>) -> InterruptReason {
        if let Some(r) = *lock(&self.forced) {
            return r;
        }
        // Checked here too: after a wake-up the silence timer can fire
        // before the heartbeat ticks again.
        if self.v2 && self.sleep.check() {
            return InterruptReason::Slept;
        }
        match e {
            Some(WireError::Io(io)) => io_reason(io),
            _ => InterruptReason::ConnectionLost,
        }
    }

    /// The connection is gone: an error carrying the reason.
    fn lost(&self, e: Option<&WireError>) -> AppError {
        let reason = self.reason(e);
        if !self.v2 {
            return disconnected(&self.who);
        }
        dropped(reason, &self.who)
    }

    /// Turn what the peer sent into the next message or the reason it ended.
    fn peer(&self, m: Option<Result<Msg, WireError>>) -> Result<Msg, AppError> {
        match m {
            Some(Ok(Msg::Cancel)) => Err(AppError::new(
                ErrorCode::Cancelled,
                format!("{} cancelled the transfer.", self.who),
            )),
            Some(Ok(Msg::Reject { code, message })) => Err(from_reject(&code, message)),
            Some(Ok(m)) => Ok(m),
            Some(Err(e)) => Err(self.lost(Some(&e))),
            None => Err(self.lost(None)),
        }
    }

    async fn put(&self, m: &Msg) -> Result<(), AppError> {
        self.wr.send(m).await.map_err(|e| self.lost(Some(&e)))
    }

    /// Write; if the connection is gone, report the reason the peer gave
    /// (e.g. the receiver cancelled) rather than a bare "connection lost".
    async fn put_or_why(&mut self, m: &Msg) -> Result<(), AppError> {
        let err = match self.wr.send(m).await {
            Ok(()) => return Ok(()),
            Err(e) => e,
        };
        match timeout(Duration::from_millis(500), self.msgs.recv()).await {
            Ok(m @ Some(Ok(_))) => Err(self.peer(m).err().unwrap_or_else(|| self.lost(Some(&err)))),
            Ok(Some(Err(e))) => Err(self.lost(Some(&e))),
            _ => Err(self.lost(Some(&err))),
        }
    }

    /// A file can't be sent; nothing of it went out yet.
    fn problem_before(&self, id: u32, problem: FileProblem) -> Msg {
        if self.protocol >= PROTOCOL_PARTS {
            Msg::FileProblem { id, problem }
        } else {
            Msg::FileFailed { id }
        }
    }

    /// A file can't be finished part-way through. Older receivers get a hash
    /// that can't match, so they drop the file and carry on.
    fn problem_during(&self, id: u32, problem: FileProblem) -> Msg {
        if self.protocol >= PROTOCOL_PARTS {
            Msg::FileProblem { id, problem }
        } else {
            Msg::FileEnd { blake3: [0u8; 32] }
        }
    }

    /// Wait for the next message from the peer, or local cancel.
    async fn next(&mut self, token: &CancellationToken) -> Result<Msg, AppError> {
        tokio::select! {
            _ = token.cancelled() => {
                let _ = self.wr.send(&Msg::Cancel).await;
                Err(AppError::cancelled())
            }
            m = self.msgs.recv() => self.peer(m),
        }
    }

    /// Non-blocking check for a cancel or error from the peer mid-stream.
    fn check(&mut self) -> Result<(), AppError> {
        match self.msgs.try_recv() {
            Ok(m) => self.peer(Some(m)).map(|_| ()),
            Err(mpsc::error::TryRecvError::Empty) => Ok(()),
            Err(mpsc::error::TryRecvError::Disconnected) => Err(self.lost(None)),
        }
    }

    /// After telling the peer why we stopped, keep reading briefly so closing
    /// the socket with unread data doesn't reset the connection and lose the
    /// message.
    async fn linger(&mut self) {
        self.wr.shutdown().await;
        let _ = timeout(Duration::from_secs(2), async {
            while self.msgs.recv().await.is_some() {}
        })
        .await;
    }

    /// Test fault: cut the connection as if the network dropped.
    fn cut(&self) -> AppError {
        *lock(&self.forced) = Some(InterruptReason::ConnectionLost);
        if let Some(k) = &self.killer {
            let _ = k.shutdown(std::net::Shutdown::Both);
        }
        self.lost(None)
    }

    /// Test fault: go silent until the other side gives up.
    async fn stall(&mut self, token: &CancellationToken) -> AppError {
        self.stalled.store(true, Ordering::SeqCst);
        loop {
            tokio::select! {
                _ = token.cancelled() => return AppError::cancelled(),
                m = self.msgs.recv() => match m {
                    Some(Ok(_)) => continue,
                    other => return self.peer(other).err().unwrap_or_else(|| self.lost(None)),
                },
            }
        }
    }
}

/// Notices this computer sleeping, on every OS: a heartbeat tick arriving
/// much later than due. Measured on both clocks, because the monotonic one
/// stops during sleep on macOS and Linux (only the wall clock jumps) but
/// keeps counting on Windows.
struct SleepWatch {
    period: Duration,
    last: Mutex<(Instant, SystemTime)>,
    slept: AtomicBool,
}

impl SleepWatch {
    fn new(period: Duration) -> Self {
        Self {
            period,
            last: Mutex::new((Instant::now(), SystemTime::now())),
            slept: AtomicBool::new(false),
        }
    }

    /// Compare with the last check; true once a sleep has been seen.
    fn check(&self) -> bool {
        let now = (Instant::now(), SystemTime::now());
        let mut last = lock(&self.last);
        if slept_between(*last, now, self.period) {
            self.slept.store(true, Ordering::SeqCst);
        }
        *last = now;
        self.slept.load(Ordering::SeqCst)
    }
}

/// Far more time passed between two ticks `period` apart than it should
/// have, by either clock. A wall clock set back counts as no time.
fn slept_between(
    prev: (Instant, SystemTime),
    now: (Instant, SystemTime),
    period: Duration,
) -> bool {
    let mono = now.0.saturating_duration_since(prev.0);
    let wall = now.1.duration_since(prev.1).unwrap_or_default();
    mono.max(wall) > period + SLEEP_GAP
}

fn io_reason(e: &std::io::Error) -> InterruptReason {
    use std::io::ErrorKind as K;
    match e.kind() {
        K::UnexpectedEof | K::ConnectionReset | K::ConnectionAborted | K::BrokenPipe => {
            InterruptReason::PeerQuit
        }
        K::NetworkUnreachable | K::NetworkDown | K::HostUnreachable | K::AddrNotAvailable => {
            InterruptReason::NetworkLost
        }
        _ => InterruptReason::ConnectionLost,
    }
}

fn reason_str(r: InterruptReason) -> String {
    serde_json::to_value(r)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_default()
}

/// A dropped connection (protocol 2), with the reason in `details.reason`.
fn dropped(reason: InterruptReason, who: &str) -> AppError {
    let message = match reason {
        InterruptReason::ConnectionLost => {
            format!("Lost contact with {who}: nothing was heard for a while.")
        }
        InterruptReason::NetworkLost => "This computer lost its network connection.".into(),
        InterruptReason::PeerQuit => {
            format!("{who} closed the connection (FilePorter quit or the computer shut down).")
        }
        InterruptReason::Slept => "This computer went to sleep during the transfer.".into(),
        InterruptReason::AppClosed => "FilePorter was closed before the transfer finished.".into(),
    };
    AppError::new(ErrorCode::PeerDisconnected, message)
        .with_details(serde_json::json!({ "reason": reason_str(reason) }))
}

/// The interrupt reason carried by a [`dropped`] error.
fn reason_of(e: &AppError) -> Option<InterruptReason> {
    if e.code != ErrorCode::PeerDisconnected {
        return None;
    }
    let r = e.details.as_ref()?.get("reason")?.clone();
    serde_json::from_value(r).ok()
}

/// Couldn't connect at all (as opposed to a connection that dropped).
fn is_unreachable(e: &AppError) -> bool {
    e.code == ErrorCode::PeerDisconnected && reason_of(e).is_none()
}

fn cant_resume() -> AppError {
    AppError::not_found("This transfer can't be resumed any more. Send it again.")
}

fn too_old(who: &str) -> AppError {
    AppError::new(
        ErrorCode::ProtocolMismatch,
        format!("{who} runs an older FilePorter that can't resume transfers. Use Retry to send everything again."),
    )
}

// ------------------------------------------------------------ file outcomes

/// One `transfer_items` row per file sent (`item-<n>`, the wire ID), so the
/// UI can list and preview them later. A few large transactions.
fn record_sent_items(store: &Store, tid: &str, sel: &Selection) {
    let rows: Vec<fp_store::transfers::TransferItemRow> = sel
        .files
        .iter()
        .enumerate()
        .map(|(i, f)| {
            let mut base = f.abs.clone();
            for _ in f.rel.split('/') {
                base.pop();
            }
            fp_store::transfers::TransferItemRow {
                item_id: format!("item-{i}"),
                seq: i as u32,
                rel_path: f.rel.clone(),
                size: f.size,
                local_path: Some(f.abs.clone()),
                base_dir: Some(base),
            }
        })
        .collect();
    for chunk in rows.chunks(5000) {
        if let Err(e) = store.transfer_items_record_many(tid, chunk, "pending") {
            tracing::warn!(error = %e, "sent files not recorded");
            return;
        }
    }
}

/// What a failed open or read means for the user.
fn problem_of(e: &std::io::Error) -> FileProblem {
    if e.kind() == std::io::ErrorKind::NotFound {
        FileProblem::Missing
    } else if is_locked(e) {
        FileProblem::Locked
    } else {
        FileProblem::Unreadable
    }
}

/// Open a file to send, checking it still has the size that was offered.
/// Also returns its modified time, to notice a change while it's read.
async fn open_for_send(
    path: &Path,
    size: u64,
) -> Result<(tokio::fs::File, Option<SystemTime>), FileProblem> {
    let file = tokio::fs::File::open(path)
        .await
        .map_err(|e| problem_of(&e))?;
    let meta = file.metadata().await.map_err(|e| problem_of(&e))?;
    if !meta.is_file() {
        return Err(FileProblem::Unreadable);
    }
    if meta.len() != size {
        return Err(FileProblem::Changed);
    }
    Ok((file, meta.modified().ok()))
}

/// The open file's size or modified time moved since it was opened.
async fn changed_since_open(file: &tokio::fs::File, size: u64, mtime: Option<SystemTime>) -> bool {
    match file.metadata().await {
        Ok(m) => m.len() != size || (mtime.is_some() && m.modified().ok() != mtime),
        Err(_) => false,
    }
}

/// Why a file of a transfer didn't arrive.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Why {
    Changed,
    Locked,
    Missing,
    Unreadable,
    /// It arrived but didn't match its hash.
    Corrupt,
    /// It arrived intact but couldn't be put in place here.
    NotSaved,
}

impl From<FileProblem> for Why {
    fn from(p: FileProblem) -> Self {
        match p {
            FileProblem::Changed => Why::Changed,
            FileProblem::Locked => Why::Locked,
            FileProblem::Missing => Why::Missing,
            FileProblem::Unreadable => Why::Unreadable,
        }
    }
}

impl Why {
    fn tag(self) -> &'static str {
        match self {
            Why::Changed => "changed",
            Why::Locked => "locked",
            Why::Missing => "missing",
            Why::Unreadable => "unreadable",
            Why::Corrupt => "corrupt",
            Why::NotSaved => "notSaved",
        }
    }
}

/// The files of a transfer that didn't make it, for one clear message.
struct Outcomes {
    total: usize,
    failed: Vec<(String, Why)>,
}

/// Files listed by name in an error's details.
const OUTCOME_DETAILS_MAX: usize = 100;

impl Outcomes {
    fn new(total: usize) -> Self {
        Self {
            total,
            failed: Vec::new(),
        }
    }

    fn add(&mut self, rel: String, why: Why) {
        self.failed.push((rel, why));
    }

    /// `None` if every file made it. `sender` names the other computer on
    /// the receiving side (where the files were read).
    fn error(&self, sender: Option<&str>) -> Option<AppError> {
        if self.failed.is_empty() {
            return None;
        }
        let (bad, total) = (self.failed.len(), self.total.max(self.failed.len()));
        let count = |w: Why| self.failed.iter().filter(|(_, x)| *x == w).count();
        let only = |w: Why| count(w) == bad;
        let files = |n: usize| if n == 1 { "file" } else { "files" };
        let on = sender.map(|w| format!(" on {w}")).unwrap_or_default();
        let message = if only(Why::Corrupt) {
            match sender {
                None => format!("{bad} of {total} files didn't arrive intact. Try sending again."),
                Some(_) => format!("{bad} of {total} files didn't arrive intact and weren't saved. Ask the sender to try again."),
            }
        } else {
            let mut parts = Vec::new();
            for (w, one, many) in [
                (
                    Why::Changed,
                    "changed while it was being sent",
                    "changed while they were being sent",
                ),
                (
                    Why::Locked,
                    "couldn't be read because it's open in another app",
                    "couldn't be read because they're open in another app",
                ),
                (
                    Why::Missing,
                    "was moved or deleted before it could be sent",
                    "were moved or deleted before they could be sent",
                ),
                (Why::Unreadable, "couldn't be read", "couldn't be read"),
                (Why::Corrupt, "didn't arrive intact", "didn't arrive intact"),
                (
                    Why::NotSaved,
                    "couldn't be saved on this computer",
                    "couldn't be saved on this computer",
                ),
            ] {
                let n = count(w);
                if n == 0 {
                    continue;
                }
                let what = if n == 1 { one } else { many };
                let place = if matches!(w, Why::Locked | Why::Unreadable) {
                    on.as_str()
                } else {
                    ""
                };
                parts.push(format!("{n} {what}{place}"));
            }
            let advice = if only(Why::Locked) {
                "Close them and send those files again."
            } else {
                "The other files arrived. Send those files again."
            };
            format!(
                "{bad} of {total} {} didn't come through: {}. {advice}",
                files(total),
                parts.join(", ")
            )
        };
        let code = if only(Why::Locked) {
            ErrorCode::FileInUse
        } else {
            ErrorCode::IntegrityFailed
        };
        let listed: Vec<serde_json::Value> = self
            .failed
            .iter()
            .take(OUTCOME_DETAILS_MAX)
            .map(|(p, w)| serde_json::json!({ "path": p, "reason": w.tag() }))
            .collect();
        Some(
            AppError::new(code, message)
                .with_details(serde_json::json!({ "failedCount": bad, "failedFiles": listed })),
        )
    }
}

// ------------------------------------------------------------- resume data

enum SendPlan<'a> {
    Fresh(&'a Selection),
    Resume,
}

/// A file as the sender offered it.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct SendFile {
    abs: PathBuf,
    rel: String,
    size: u64,
    /// Nanoseconds since 1970, when picked.
    mtime: Option<u64>,
}

fn mtime_ns(t: Option<SystemTime>) -> Option<u64> {
    t?.duration_since(SystemTime::UNIX_EPOCH)
        .ok()
        .map(|d| d.as_nanos() as u64)
}

impl From<&crate::selection::SelFile> for SendFile {
    fn from(f: &crate::selection::SelFile) -> Self {
        Self {
            abs: f.abs.clone(),
            rel: f.rel.clone(),
            size: f.size,
            mtime: mtime_ns(f.mtime),
        }
    }
}

impl SendFile {
    /// Same size and modified time as when it was offered.
    fn unchanged(&self) -> bool {
        std::fs::metadata(&self.abs).is_ok_and(|m| {
            m.len() == self.size
                && (self.mtime.is_none() || mtime_ns(m.modified().ok()) == self.mtime)
        })
    }
}

#[derive(Serialize, Deserialize)]
struct SendManifest {
    files: Vec<SendFile>,
}

/// What the receiver agreed to, kept for resume.
#[derive(Serialize, Deserialize)]
struct RecvPlan {
    dest: PathBuf,
    items: Vec<TransferItemSummary>,
    files: Vec<WireFile>,
    /// Sanitised relative paths, one per file.
    rels: Vec<PathBuf>,
    skip: HashSet<u32>,
    choices: Vec<(u32, ConflictPolicy)>,
}

/// The file whose partial data a receiver's resume record points at.
fn kept_target(rec: &ResumeRecord) -> Option<PathBuf> {
    if rec.role != ResumeRole::Receiver {
        return None;
    }
    let id = rec.current_file?;
    let plan: RecvPlan = serde_json::from_str(&rec.manifest).ok()?;
    let i = plan.files.iter().position(|f| f.id == id)?;
    Some(plan.dest.join(plan.rels.get(i)?))
}

/// The partial file a receiver's resume record points at.
fn kept_part(rec: &ResumeRecord) -> Option<PathBuf> {
    kept_target(rec).map(|t| part_path(&t))
}

/// A kept partial file, re-hashed and ready to continue.
struct Pending {
    id: u32,
    offset: u64,
    hasher: blake3::Hasher,
    file: tokio::fs::File,
    part: PathBuf,
}

/// Open the kept partial file, cut it to the length known to be on disk,
/// and hash that much. `None` (and the stale part removed) if it's unusable.
async fn prepare_partial(
    plan: &RecvPlan,
    rec: &ResumeRecord,
    done: &HashSet<u32>,
) -> Option<Pending> {
    let id = rec.current_file?;
    let part = kept_part(rec)?;
    let size = plan.files.iter().find(|f| f.id == id)?.size_bytes;
    let offset = rec.current_offset;
    if done.contains(&id) || plan.skip.contains(&id) || offset > size {
        // SAFE: removes or finalises a partial download (.part) that this transfer created
        let _ = std::fs::remove_file(&part);
        return None;
    }
    let kept = part.clone();
    let res = tokio::task::spawn_blocking(move || -> std::io::Result<_> {
        use std::io::{Read, Seek, SeekFrom};
        let mut f = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&part)?;
        if f.metadata()?.len() < offset {
            drop(f);
            // SAFE: removes or finalises a partial download (.part) that this transfer created
            let _ = std::fs::remove_file(&part);
            return Err(std::io::Error::other(
                "partial file is shorter than recorded",
            ));
        }
        f.set_len(offset)?;
        f.seek(SeekFrom::Start(0))?;
        let mut hasher = blake3::Hasher::new();
        std::io::copy(&mut (&mut f).take(offset), &mut hasher)?;
        f.seek(SeekFrom::Start(offset))?;
        Ok((f, hasher))
    })
    .await
    .ok()?;
    match res {
        Ok((f, hasher)) => Some(Pending {
            id,
            offset,
            hasher,
            file: tokio::fs::File::from_std(f),
            part: kept,
        }),
        Err(e) => {
            tracing::info!(error = %e, "kept partial file not usable; that file starts over");
            None
        }
    }
}

/// BLAKE3 state after the first `n` bytes of `path`.
async fn hash_prefix(path: PathBuf, n: u64) -> std::io::Result<blake3::Hasher> {
    tokio::task::spawn_blocking(move || {
        use std::io::Read;
        let f = std::fs::File::open(path)?;
        let mut hasher = blake3::Hasher::new();
        let copied = std::io::copy(&mut f.take(n), &mut hasher)?;
        if copied != n {
            return Err(std::io::Error::other("file is shorter than expected"));
        }
        Ok(hasher)
    })
    .await
    .map_err(std::io::Error::other)?
}

/// Upload limit: a token bucket with a quarter second of burst.
struct Limiter {
    tokens: f64,
    last: Instant,
}

impl Limiter {
    fn new() -> Self {
        Self {
            tokens: 0.0,
            last: Instant::now(),
        }
    }

    async fn take(&mut self, n: usize, kbps: u32) {
        let now = Instant::now();
        if kbps == 0 {
            self.tokens = 0.0;
            self.last = now;
            return;
        }
        let rate = kbps as f64 * 125.0; // bytes per second
        self.tokens = (self.tokens + rate * (now - self.last).as_secs_f64()).min(rate / 4.0);
        self.last = now;
        self.tokens -= n as f64;
        if self.tokens < 0.0 {
            tokio::time::sleep(Duration::from_secs_f64(-self.tokens / rate)).await;
        }
    }
}

// --------------------------------------------------------------- receiving

struct Incoming {
    id: u32,
    target: PathBuf,
    part: PathBuf,
    file: tokio::fs::File,
    hasher: blake3::Hasher,
    written: u64,
    expected: u64,
    /// Bytes written since the last checkpoint.
    unsynced: u64,
}

/// Flush a received file in groups: up to this many files or bytes share one
/// full disk flush. Flushing each 4 KB file on its own capped transfers at
/// ~200 files/s on macOS (each full flush is ~5 ms).
const BATCH_FILES: usize = 256;
const BATCH_BYTES: u64 = 64 * 1024 * 1024;

/// A received file that matched its hash, waiting to be put in place.
struct Verified {
    id: u32,
    target: PathBuf,
    part: PathBuf,
    rel: String,
    size: u64,
}

#[derive(Default)]
struct Batch {
    files: Vec<Verified>,
    bytes: u64,
    /// Existing names by NFC, kept across batches.
    names: ExistingNames,
    /// Handles for the batch's flush: the newest file's on macOS and Linux
    /// (one flush covers all), every file's elsewhere (Windows).
    handles: Vec<tokio::fs::File>,
}

impl Batch {
    fn keep(&mut self, f: tokio::fs::File) {
        if cfg!(any(target_vendor = "apple", target_os = "linux")) {
            self.handles.clear();
        }
        self.handles.push(f);
    }
}

/// What committing a [`Batch`] found out: the collision-name registry
/// (threaded through to the next batch) and which file ids didn't make it.
struct CommitOutcome {
    names: ExistingNames,
    bad: Vec<u32>,
}

/// Flush `batch`'s files to disk with one shared sync, put each in its
/// final place, and record them (history rows, and resume notes if
/// `record` is set) in one database write. A file only ever appears under
/// its real name after it matched the sender's hash and reached the disk.
/// Free function (not a method) so it can be awaited inline via
/// [`Node::commit`] or handed to [`tokio::spawn`] via
/// [`Node::spawn_commit`] without borrowing `Node`.
async fn commit_batch(
    batch: Batch,
    choices: HashMap<u32, ConflictPolicy>,
    record: Option<String>,
    tid: String,
    dest: PathBuf,
    trash: Trash,
    store: Arc<Store>,
) -> CommitOutcome {
    let Batch {
        files,
        names,
        handles,
        ..
    } = batch;
    if files.is_empty() {
        return CommitOutcome {
            names,
            bad: Vec::new(),
        };
    }
    let synced = full_sync(handles).await.map_err(|e| e.to_string());
    let files: Vec<(Verified, Option<ConflictPolicy>)> = files
        .into_iter()
        .map(|v| {
            let c = choices.get(&v.id).copied();
            (v, c)
        })
        .collect();
    let ids: Vec<u32> = files.iter().map(|(v, _)| v.id).collect();
    let dest_dir = dest.clone();
    let placed = tokio::task::spawn_blocking(move || {
        let mut names = names;
        let mut rows = Vec::new();
        let mut bad = Vec::new();
        for (v, choice) in files {
            if let Err(e) = &synced {
                tracing::warn!(error = %e, "received files couldn't be flushed to disk");
                // SAFE: removes or finalises a partial download (.part) that this transfer created
                let _ = std::fs::remove_file(&v.part);
                bad.push(v.id);
                continue;
            }
            match place(&v, choice, &trash, &mut names) {
                Ok(final_path) => {
                    rows.push(fp_store::transfers::TransferItemRow {
                        item_id: format!("item-{}", v.id),
                        seq: v.id,
                        rel_path: local_rel(&final_path, &dest_dir).unwrap_or(v.rel),
                        size: v.size,
                        local_path: Some(final_path),
                        base_dir: Some(dest_dir.clone()),
                    });
                }
                Err(e) => {
                    tracing::warn!(error = %e, "received file couldn't be put in place");
                    // SAFE: removes or finalises a partial download (.part) that this transfer created
                    let _ = std::fs::remove_file(&v.part);
                    bad.push(v.id);
                }
            }
        }
        (rows, bad, names)
    })
    .await;
    let (rows, bad, names) = match placed {
        Ok((rows, bad, names)) => (rows, bad, names),
        Err(e) => {
            tracing::error!(error = %e, "putting received files in place stopped");
            // The names registry was moved into the panicked task and is
            // gone with it; the same as the pre-pipelining behaviour.
            (Vec::new(), ids, ExistingNames::default())
        }
    };
    let placed_ids: Vec<u32> = rows.iter().map(|r| r.seq).collect();
    let saved = tokio::task::spawn_blocking(move || {
        if let Err(e) = store.transfer_items_record_many(&tid, &rows, "done") {
            tracing::warn!(error = %e, "received files not recorded");
        }
        if let Some(tid) = record {
            if let Err(e) = store.resume_add_done(&tid, &placed_ids) {
                tracing::warn!(error = %e, "finished files not recorded for resume");
            }
        }
    })
    .await;
    if let Err(e) = saved {
        tracing::warn!(error = %e, "received files not recorded");
    }
    CommitOutcome { names, bad }
}

/// Join a background [`Node::spawn_commit`], if one is running, folding its
/// updated collision-name registry back into `batch` (which by now has
/// moved on to collecting the next batch) and its failures into `fails`.
/// Called before a new batch starts its own commit, and before anything
/// that must see every file as finished (`AllSent`, or this receive loop
/// ending for any reason) -- so at most one commit is ever in flight.
async fn join_inflight(
    inflight: &mut Option<tokio::task::JoinHandle<CommitOutcome>>,
    batch: &mut Batch,
    fails: &mut Failures,
) {
    let Some(h) = inflight.take() else { return };
    match h.await {
        Ok(out) => {
            batch.names = out.names;
            for id in out.bad {
                fails.add(id, Why::NotSaved);
            }
        }
        Err(e) => tracing::error!(error = %e, "a batch commit task panicked"),
    }
}

/// Per-file step of the two-step flush.
/// macOS: plain `fsync` hands the file's data to the drive (cheap); the
/// batch's `F_FULLFSYNC` then empties the drive's cache for all of them.
/// Linux and Windows: nothing here; the batch flush does the work.
async fn light_sync(f: &tokio::fs::File) -> std::io::Result<()> {
    #[cfg(target_vendor = "apple")]
    {
        use std::os::fd::AsRawFd;
        let std = f.try_clone().await?.into_std().await;
        tokio::task::spawn_blocking(move || {
            // SAFETY: `std` owns a valid descriptor for the whole call.
            if unsafe { libc::fsync(std.as_raw_fd()) } == 0 {
                Ok(())
            } else {
                Err(std::io::Error::last_os_error())
            }
        })
        .await
        .map_err(std::io::Error::other)?
    }
    #[cfg(not(target_vendor = "apple"))]
    {
        let _ = f;
        Ok(())
    }
}

/// Batch step of the two-step flush; see [`light_sync`].
/// macOS: `F_FULLFSYNC` on the newest file. Linux: one `syncfs`. Windows
/// (and elsewhere): one blocking pass of `FlushFileBuffers` over the
/// batch's files, instead of a flush as each file arrives.
async fn full_sync(handles: Vec<tokio::fs::File>) -> std::io::Result<()> {
    #[cfg(target_vendor = "apple")]
    {
        // std's sync_all is F_FULLFSYNC on Apple platforms.
        match handles.into_iter().last() {
            Some(f) => f.sync_all().await,
            None => Ok(()),
        }
    }
    #[cfg(target_os = "linux")]
    {
        use std::os::fd::AsRawFd;
        let Some(f) = handles.into_iter().last() else {
            return Ok(());
        };
        let std = f.into_std().await;
        tokio::task::spawn_blocking(move || {
            // SAFETY: `std` owns a valid descriptor for the whole call.
            if unsafe { libc::syncfs(std.as_raw_fd()) } == 0 {
                Ok(())
            } else {
                Err(std::io::Error::last_os_error())
            }
        })
        .await
        .map_err(std::io::Error::other)?
    }
    #[cfg(not(any(target_vendor = "apple", target_os = "linux")))]
    {
        let mut files = Vec::with_capacity(handles.len());
        for f in handles {
            files.push(f.into_std().await);
        }
        tokio::task::spawn_blocking(move || {
            // sync_all is FlushFileBuffers on Windows.
            files.iter().try_for_each(|f| f.sync_all())
        })
        .await
        .map_err(std::io::Error::other)?
    }
}

fn discard(cur: &mut Option<Incoming>) {
    if let Some(c) = cur.take() {
        drop(c.file);
        // SAFE: removes or finalises a partial download (.part) that this transfer created
        let _ = std::fs::remove_file(&c.part);
    }
}

/// Sanitised relative paths, one per file, or Err if the offer is unsafe.
fn validate_offer(o: &Offer) -> Result<Vec<PathBuf>, ()> {
    let id_ok = o.transfer_id.len() <= 64
        && o.transfer_id.starts_with("tx-")
        && o.transfer_id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-');
    if !id_ok || o.files.is_empty() || o.files.len() > MAX_FILES || o.items.len() > MAX_FILES {
        return Err(());
    }
    let mut ids = HashSet::new();
    let mut out = Vec::with_capacity(o.files.len());
    for f in &o.files {
        let p = sanitize_rel(&f.rel_path).ok_or(())?;
        if !ids.insert(f.id) {
            return Err(());
        }
        out.push(p);
    }
    // Two entries mapping to one file (e.g. "A.txt" and "a.txt" on a
    // case-insensitive disk, or "a:b" and "a_b") would race: the later one
    // is renamed "name (2)".
    let renamed = dedupe_rels(&mut out, NameLimit::HOST);
    if renamed > 0 {
        tracing::info!(renamed, "names that would collide were renamed");
    }
    Ok(out)
}

/// Throttled progress events with a smoothed speed and time left.
struct Progress {
    tid: String,
    device_id: String,
    total: u64,
    file_count: u32,
    bytes: u64,
    files: u32,
    last: Option<Instant>,
    current: Option<String>,
    /// Smoothed bytes per second (0 = not measured yet).
    rate: f64,
    /// Time and byte count of the last speed sample.
    sample: (Instant, u64),
    resumed_from: Option<u64>,
}

/// Weight of the newest speed sample (samples come ~10 times a second).
const RATE_ALPHA: f64 = 0.15;

impl Progress {
    fn new(tid: &str, device_id: &str, total: u64, file_count: u32) -> Self {
        Self {
            tid: tid.into(),
            device_id: device_id.into(),
            total,
            file_count,
            bytes: 0,
            files: 0,
            last: None,
            current: None,
            rate: 0.0,
            sample: (Instant::now(), 0),
            resumed_from: None,
        }
    }

    /// A resumed transfer starts with these bytes and files already there.
    fn resume_from(&mut self, bytes: u64, files: u32) {
        self.bytes = bytes;
        self.files = files;
        self.sample.1 = bytes;
        self.resumed_from = Some(bytes);
    }

    /// The sender continued a partial file: count its bytes as already there.
    fn add_resumed(&mut self, n: u64) {
        self.bytes += n;
        self.sample.1 += n;
        self.resumed_from = Some(self.resumed_from.unwrap_or(0) + n);
    }

    fn add(&mut self, node: &Node, n: u64, item: &str) {
        self.bytes += n;
        if self.current.as_deref() != Some(item) {
            self.current = Some(item.to_string());
        }
        if self.last.is_none_or(|l| l.elapsed() >= PROGRESS_EVERY) {
            self.emit_now(node);
        }
    }

    fn file_done(&mut self, node: &Node) {
        self.files += 1;
        if self.last.is_none_or(|l| l.elapsed() >= PROGRESS_EVERY) {
            self.emit_now(node);
        }
    }

    fn update_rate(&mut self, now: Instant) {
        let dt = (now - self.sample.0).as_secs_f64();
        let min = if self.rate == 0.0 { 0.001 } else { 0.05 };
        if dt < min || (self.rate == 0.0 && self.bytes == self.sample.1) {
            return;
        }
        let inst = self.bytes.saturating_sub(self.sample.1) as f64 / dt;
        self.rate = if self.rate == 0.0 {
            inst
        } else {
            RATE_ALPHA * inst + (1.0 - RATE_ALPHA) * self.rate
        };
        self.sample = (now, self.bytes);
    }

    fn emit_now(&mut self, node: &Node) {
        let now = Instant::now();
        self.last = Some(now);
        self.update_rate(now);
        let left = self.total.saturating_sub(self.bytes);
        let bps = (self.rate >= 1.0).then_some(self.rate as u64);
        let seconds_left = if left == 0 {
            Some(0)
        } else {
            bps.map(|r| left.div_ceil(r))
        };
        node.emit(
            ev::TRANSFER_PROGRESS,
            &TransferProgress {
                transfer_id: self.tid.clone(),
                device_id: self.device_id.clone(),
                bytes_done: self.bytes,
                total_bytes: self.total,
                files_done: self.files,
                file_count: self.file_count,
                bytes_per_second: bps.or((left == 0).then_some(0)),
                seconds_left,
                resumed_from_bytes: self.resumed_from,
                current_item: self.current.clone(),
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn offer(paths: &[&str]) -> Offer {
        Offer {
            transfer_id: "tx-123".into(),
            title: "t".into(),
            items: vec![],
            files: paths
                .iter()
                .enumerate()
                .map(|(i, p)| WireFile {
                    id: i as u32,
                    rel_path: p.to_string(),
                    size_bytes: 1,
                })
                .collect(),
        }
    }

    #[test]
    fn offers_with_unsafe_paths_are_refused_and_collisions_renamed() {
        assert!(validate_offer(&offer(&["a/b.txt", "c.txt"])).is_ok());
        assert!(validate_offer(&offer(&["../evil"])).is_err());
        assert!(validate_offer(&offer(&["/etc/passwd"])).is_err());
        // Names that would land on one file no longer sink the offer.
        let got = validate_offer(&offer(&["a:b", "a_b"])).unwrap();
        assert_eq!(got, [PathBuf::from("a_b"), PathBuf::from("a_b (2)")]);
        let got = validate_offer(&offer(&["A.txt", "a.txt"])).unwrap();
        assert_eq!(got, [PathBuf::from("A.txt"), PathBuf::from("a (2).txt")]);
        assert!(validate_offer(&offer(&[])).is_err());
        let mut o = offer(&["x", "y"]);
        o.files[1].id = 0;
        assert!(validate_offer(&o).is_err(), "duplicate ids");
        let mut o = offer(&["x"]);
        o.transfer_id = "../../x".into();
        assert!(validate_offer(&o).is_err());
    }

    #[test]
    fn drop_reasons_round_trip_through_errors() {
        for r in [
            InterruptReason::ConnectionLost,
            InterruptReason::NetworkLost,
            InterruptReason::PeerQuit,
            InterruptReason::Slept,
            InterruptReason::AppClosed,
        ] {
            let e = dropped(r, "Desk PC");
            assert_eq!(reason_of(&e), Some(r));
            assert!(!is_unreachable(&e));
        }
        assert!(is_unreachable(&unreachable_err("Desk PC")));
        assert_eq!(reason_of(&AppError::cancelled()), None);
        let eof = std::io::Error::from(std::io::ErrorKind::UnexpectedEof);
        assert_eq!(io_reason(&eof), InterruptReason::PeerQuit);
        let down = std::io::Error::from(std::io::ErrorKind::NetworkDown);
        assert_eq!(io_reason(&down), InterruptReason::NetworkLost);
    }

    #[test]
    fn sleep_is_noticed_on_either_clock() {
        let p = Duration::from_secs(5);
        let (i0, w0) = (Instant::now(), SystemTime::now());
        let h = Duration::from_secs(3600);
        // macOS / Linux: the monotonic clock stood still, the wall clock jumped.
        assert!(slept_between((i0, w0), (i0 + p, w0 + h), p));
        // Windows: both clocks jumped.
        assert!(slept_between((i0, w0), (i0 + h, w0 + h), p));
        // Awake: on time, or a little late.
        assert!(!slept_between((i0, w0), (i0 + p, w0 + p), p));
        assert!(!slept_between(
            (i0, w0),
            (i0 + Duration::from_secs(9), w0 + Duration::from_secs(9)),
            p
        ));
        // The wall clock set back an hour isn't sleep.
        assert!(!slept_between((i0, w0 + h), (i0 + p, w0), p));
        // A fresh watch hasn't seen any sleep.
        assert!(!SleepWatch::new(p).check());
    }

    #[tokio::test]
    async fn limiter_paces_to_the_rate() {
        let mut l = Limiter::new();
        let t0 = Instant::now();
        // 800 kbps = 100,000 bytes/s; 50,000 bytes ≈ 0.5 s minus the burst.
        for _ in 0..10 {
            l.take(5_000, 800).await;
        }
        let secs = t0.elapsed().as_secs_f64();
        assert!((0.2..2.0).contains(&secs), "{secs}");
        // No limit: no waiting.
        let t1 = Instant::now();
        for _ in 0..100 {
            l.take(1 << 20, 0).await;
        }
        assert!(t1.elapsed() < Duration::from_millis(50));
    }

    #[test]
    fn speed_is_smoothed_and_time_left_follows() {
        let mut p = Progress::new("tx-1", "d", 10_000_000, 1);
        let t0 = p.sample.0;
        p.bytes = 1_000_000;
        p.update_rate(t0 + Duration::from_secs(1));
        assert!((p.rate - 1_000_000.0).abs() < 1.0);
        // A burst moves the average only part of the way.
        p.bytes = 4_000_000;
        p.update_rate(t0 + Duration::from_secs(2));
        assert!(p.rate > 1_000_000.0 && p.rate < 2_000_000.0, "{}", p.rate);
    }
}
