use std::collections::BTreeMap;
use std::path::PathBuf;

use async_trait::async_trait;
use gakode_core::{InputEvent, ProjectId, TermId};
use serde::{Deserialize, Serialize};
use tokio::sync::{broadcast, watch};

use crate::ServiceError;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum TermKind {
    Shell,
    Editor {
        path: Option<PathBuf>,
        line: Option<u32>,
    },
    Command {
        argv: Vec<String>,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TermOpen {
    pub project: Option<ProjectId>,
    pub cwd: PathBuf,
    pub kind: TermKind,
    pub title: Option<String>,
    pub cols: u16,
    pub rows: u16,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Color {
    Index(u8),
    Rgb(u8, u8, u8),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Style {
    pub fg: Option<Color>,
    pub bg: Option<Color>,
    pub attrs: u16,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Run {
    pub text: String,
    pub cells: u16,
    pub style: Style,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Row {
    pub y: u32,
    pub runs: Vec<Run>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CursorShape {
    Block,
    Beam,
    Underline,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Cursor {
    pub row: u16,
    pub col: u16,
    pub shape: CursorShape,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TermFrame {
    pub rev: u64,
    pub full: bool,
    pub cols: u16,
    pub rows: u16,
    pub changed: Vec<Row>,
    pub cursor: Option<Cursor>,
    pub mouse: bool,
    pub title: String,
    pub scrollback: u32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TermSummary {
    pub id: TermId,
    pub project: Option<ProjectId>,
    pub title: String,
    pub kind: TermKind,
    pub exited: Option<i32>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum TermEffect {
    Clipboard { term: TermId, text: String },
    Bell { term: TermId },
    Exited { term: TermId, code: Option<i32> },
}

#[async_trait]
pub trait Terminals: Send + Sync {
    fn watch_list(&self) -> watch::Receiver<Vec<TermSummary>>;
    async fn open(
        &self,
        open: TermOpen,
        env: BTreeMap<String, String>,
    ) -> Result<TermId, ServiceError>;
    fn revision(&self, id: &TermId) -> Result<watch::Receiver<u64>, ServiceError>;
    fn frame(&self, id: &TermId, since: Option<u64>) -> Result<TermFrame, ServiceError>;
    fn scrollback(&self, id: &TermId, from: u32, count: u16) -> Result<Vec<Row>, ServiceError>;
    async fn input(&self, id: &TermId, event: InputEvent) -> Result<(), ServiceError>;
    fn resize(&self, id: &TermId, cols: u16, rows: u16) -> Result<(), ServiceError>;
    fn rename(&self, id: &TermId, title: String) -> Result<(), ServiceError>;
    async fn close(&self, id: &TermId) -> Result<(), ServiceError>;
    fn side_effects(&self) -> broadcast::Receiver<TermEffect>;
    async fn shutdown(&self);
}
