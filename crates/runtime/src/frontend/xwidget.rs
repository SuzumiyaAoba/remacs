//! Messages between the Lisp xwidget model and a native browser.

#[derive(Debug)]
pub enum XwidgetOperation {
    Create {
        width: u32,
        height: u32,
        related: Option<u64>,
    },
    Close,
    Navigate(String),
    History(i32),
    HistoryList(Option<usize>),
    Zoom(f64),
    Stop,
    Search(XwidgetSearch),
    SearchAgain {
        backwards: bool,
    },
    FinishSearch,
    Key {
        key: XwidgetKey,
        modifiers: i128,
    },
    Evaluate {
        script: String,
        callback: Option<u64>,
    },
    View(usize),
    DeleteView(usize),
    Status,
}

#[derive(Clone, Debug)]
pub struct XwidgetSearch {
    pub query: String,
    pub case_insensitive: bool,
    pub backwards: bool,
    pub wrap: bool,
}

#[derive(Debug)]
pub enum XwidgetKey {
    Character(char),
    Named(String),
}

#[derive(Debug, Default)]
pub struct XwidgetStatus {
    pub uri: String,
    pub title: String,
    pub progress: f64,
}

#[derive(Debug)]
pub enum XwidgetReply {
    Done,
    Status(XwidgetStatus),
    History(Vec<(i32, String, String)>),
    View(Option<[i128; 6]>),
    ScriptBlocked,
}

#[derive(Clone, Debug, PartialEq)]
pub enum XwidgetScriptValue {
    Nil,
    Bool(bool),
    Integer(i64),
    Float(f64),
    String(String),
    Array(Vec<Self>),
    Object(Vec<(String, Self)>),
}

#[derive(Clone, Debug, PartialEq)]
pub enum XwidgetNotice {
    LoadChanged {
        widget: u64,
        stage: &'static str,
    },
    DownloadRequested {
        widget: u64,
        uri: String,
        mime_type: String,
        filename: String,
    },
    ScriptFinished {
        widget: u64,
        callback: u64,
        value: Option<XwidgetScriptValue>,
    },
    ViewPlaced {
        widget: u64,
        window: usize,
        geometry: [i128; 6],
    },
}

pub trait XwidgetBackend {
    fn request(&self, widget: u64, operation: XwidgetOperation) -> Result<XwidgetReply, String>;
}
