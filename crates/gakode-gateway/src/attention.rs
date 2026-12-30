use gakode_contracts::{AttentionItem, Decision};
use gakode_core::AttentionId;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Mutex;
use tokio::sync::{oneshot, watch};

pub(crate) enum Resolution {
    Explicit(Decision),
    Remembered,
    AutoEdit,
}

struct PendingEntry {
    root: PathBuf,
    tx: oneshot::Sender<Resolution>,
}

pub(crate) struct AttentionState {
    sender: watch::Sender<Vec<AttentionItem>>,
    pending: Mutex<HashMap<AttentionId, PendingEntry>>,
}

impl AttentionState {
    pub fn new() -> Self {
        let (sender, _) = watch::channel(Vec::new());
        Self {
            sender,
            pending: Mutex::new(HashMap::new()),
        }
    }

    pub fn watch(&self) -> watch::Receiver<Vec<AttentionItem>> {
        self.sender.subscribe()
    }

    pub fn snapshot(&self) -> Vec<AttentionItem> {
        self.sender.borrow().clone()
    }

    pub fn root_of(&self, id: &AttentionId) -> Option<PathBuf> {
        self.pending.lock().unwrap().get(id).map(|e| e.root.clone())
    }

    pub fn push(&self, item: AttentionItem, root: PathBuf) -> oneshot::Receiver<Resolution> {
        let (tx, rx) = oneshot::channel();
        self.pending
            .lock()
            .unwrap()
            .insert(item.id.clone(), PendingEntry { root, tx });
        self.sender.send_modify(|v| v.push(item));
        rx
    }

    /// Atomically claims the pending slot for `id`, if still unresolved, and removes it from the
    /// published list. Only one caller ever receives `Some` for a given id: this is what makes the
    /// first decision win and later ones observe `AlreadyResolved`.
    pub fn take(&self, id: &AttentionId) -> Option<(oneshot::Sender<Resolution>, AttentionItem)> {
        let entry = self.pending.lock().unwrap().remove(id)?;
        let mut taken = None;
        self.sender.send_modify(|v| {
            if let Some(pos) = v.iter().position(|i| &i.id == id) {
                taken = Some(v.remove(pos));
            }
        });
        taken.map(|item| (entry.tx, item))
    }
}
