use crate::DaemonParts;
use crate::focus::Focus;
use crate::session::ClientWriter;
use crate::term_size::TermSizeTracker;
use gakode_contracts::Overview;
use gakode_core::{ChatId, TermId};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

pub(crate) struct Shared {
    pub(crate) parts: DaemonParts,
    pub(crate) overview_rx: watch::Receiver<Overview>,
    pub(crate) focus: Focus,
    pub(crate) shutdown: CancellationToken,
    pub(crate) clients: Mutex<HashMap<u64, Arc<ClientWriter>>>,
    pub(crate) term_watchers: Mutex<HashMap<TermId, HashSet<u64>>>,
    pub(crate) term_last_input: Mutex<HashMap<TermId, u64>>,
    pub(crate) term_size: Mutex<TermSizeTracker>,
    pub(crate) env: Mutex<BTreeMap<String, String>>,
    /// Chat ids whose next Finished/Failed transition should raise no
    /// notification: set by a project close for the chats it stopped, and
    /// consumed (removed) by `notify::handle_chats` once that transition is
    /// seen, or by a later `ChatSend` to that chat.
    pub(crate) quiet_chats: Mutex<HashSet<ChatId>>,
    next_client_id: AtomicU64,
}

impl Shared {
    pub(crate) fn new(
        parts: DaemonParts,
        overview_rx: watch::Receiver<Overview>,
        shutdown: CancellationToken,
    ) -> Arc<Self> {
        Arc::new(Self {
            parts,
            overview_rx,
            focus: Focus::default(),
            shutdown,
            clients: Mutex::new(HashMap::new()),
            term_watchers: Mutex::new(HashMap::new()),
            term_last_input: Mutex::new(HashMap::new()),
            term_size: Mutex::new(TermSizeTracker::default()),
            env: Mutex::new(BTreeMap::new()),
            quiet_chats: Mutex::new(HashSet::new()),
            next_client_id: AtomicU64::new(1),
        })
    }

    pub(crate) fn next_client_id(&self) -> u64 {
        self.next_client_id.fetch_add(1, Ordering::Relaxed)
    }

    /// Removes `term` from all per-terminal bookkeeping (watchers, last input,
    /// leader/size tracking). Called when a terminal exits, so a reused id never
    /// inherits stale leadership state.
    pub(crate) fn forget_term(&self, term: &TermId) {
        self.term_watchers.lock().unwrap().remove(term);
        self.term_last_input.lock().unwrap().remove(term);
        self.term_size.lock().unwrap().forget(term);
    }
}
