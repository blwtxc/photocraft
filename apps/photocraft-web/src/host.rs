//! Host mode: a page that runs PhotoCraft in an `<iframe>` (`?host=parent`) sends the file to open and stores what
//! PhotoCraft saves and exports, instead of the browser picking and downloading files. The messages are
//! `craft-web-host`'s, the contract of every Craft app's web build, with the `photocraft:` prefix; which kind of save a
//! file goes out as is decided in `crate::host_saves`. For page authors: `packaging/web/README.md`, "Host mode".

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use craft_web_host::SaveKind;
use craft_web_host::web::{BytesRefused, FileData, Host, Message};
use photocraft_doc::DocId;
use photocraft_ui_egui::{DocumentWrite, DocumentWriteKind, PhotocraftApp, Services};

use crate::host_saves::{Asked, HostSaves, Kind};

/// The app id in the messages (`photocraft:ready`).
const APP: &str = "photocraft";
/// The largest file taken from the host, refused before it is copied into the app's memory.
const MAX_OPEN_BYTES: usize = 512 << 20;

/// The page hosting PhotoCraft. Clones share the one connection.
#[derive(Clone)]
pub struct Bridge(Rc<Inner>);

struct Inner {
    host: Host,
    /// What the host calls itself (`?hostName=`), for the interface.
    name: Option<String>,
    /// The host answers saves (`?save=managed`).
    managed: bool,
    saves: RefCell<HostSaves<DocId>>,
    /// Files the host sent, for the next frame.
    files: RefCell<Vec<(String, Vec<u8>)>>,
    /// Ids of stored saves, for the next frame.
    answers: RefCell<Vec<String>>,
    /// The host's file on its way to becoming a document, which can wait for a question to the user: its name and the
    /// documents that were open before it.
    opening: RefCell<Option<(String, Vec<DocId>)>>,
    /// The host's first file opened or was refused. Until then "nothing is unsaved" says nothing about it.
    settled: Cell<bool>,
    /// Woken when a message arrives.
    ctx: RefCell<Option<egui::Context>>,
}

impl Bridge {
    /// The page hosting PhotoCraft on `canvas`, or `None` when none does: the normal app, with downloads.
    pub fn connect(canvas: &web_sys::Element, query: &str) -> Option<Self> {
        let host = Host::connect(APP, canvas)?;
        let params = web_sys::UrlSearchParams::new_with_str(query).ok();
        let param = |name: &str| params.as_ref().and_then(|p| p.get(name));
        let managed = param("save").as_deref() == Some("managed");
        let bridge = Self(Rc::new(Inner {
            host,
            name: param("hostName").as_deref().and_then(crate::host_saves::host_name),
            managed,
            saves: RefCell::new(HostSaves::new(managed)),
            files: RefCell::default(),
            answers: RefCell::default(),
            opening: RefCell::default(),
            settled: Cell::new(false),
            ctx: RefCell::default(),
        }));
        let heard = bridge.clone();
        bridge.0.host.listen(move |message| heard.hear(message));
        Some(bridge)
    }

    fn hear(&self, message: Message) {
        match message {
            Message::Open { name, data } => self.receive(name.as_deref(), &data),
            Message::Saved { id } => self.0.answers.borrow_mut().push(id),
            Message::AttachPdf { name, .. } => self.post_failed(&format!("photocraft:attach-pdf {name}: PhotoCraft attaches no PDF pages")),
            // PhotoCraft takes no host fonts (the contract lets an app ignore them) and hands nothing off.
            Message::Host { .. } | Message::Fonts { .. } | Message::HandoffDone { .. } => {}
        }
        if let Some(ctx) = &*self.0.ctx.borrow() {
            ctx.request_repaint();
        }
    }

    /// A file from the host, queued for the next frame or refused.
    fn receive(&self, name: Option<&str>, data: &FileData) {
        let Some(name) = name else {
            self.post_failed("photocraft:open needs the file's `name`: PhotoCraft opens a file by its extension");
            return;
        };
        let why = match data.bytes(MAX_OPEN_BYTES) {
            Ok(bytes) => {
                self.0.files.borrow_mut().push((name.to_owned(), bytes));
                return;
            }
            Err(BytesRefused::NotBytes) => "PhotoCraft opens a file sent as `bytes`, not as `file`".to_owned(),
            Err(BytesRefused::TooLarge { size }) => format!("its {size} bytes are over the {} MiB a host can open", MAX_OPEN_BYTES >> 20),
            Err(BytesRefused::NoMemory { size }) => format!("there is no memory for its {size} bytes"),
            // Unreadable, and any reason a later craft-web-host adds.
            Err(_) => "its `bytes` couldn't be read".to_owned(),
        };
        self.post_failed(&format!("photocraft:open {name}: {why}"));
    }

    /// Sends every save and export to the host. Nothing falls back to a download: a host's frame usually may not
    /// start one, and the user would look for the file in the wrong place.
    pub fn serve(&self, services: &mut Services) {
        let exports = self.clone();
        services.write = Some(Box::new(move |path: &str, bytes: &[u8]| exports.post(file_name(path), bytes, None, Kind::Export)));
        let saves = self.clone();
        services.write_document = Some(Box::new(move |write: DocumentWrite<'_>| saves.save(&write)));
        // A host that doesn't answer has the file once it is handed over.
        services.write_unconfirmed = self.0.managed;
        services.write_answered = self.0.managed;
        services.export_destination = self.0.name.clone();
        let failures = self.clone();
        services.open_failed = Some(Box::new(move |name: &str, message: &str| failures.open_failed(name, message)));
    }

    fn save(&self, write: &DocumentWrite<'_>) -> Result<(), String> {
        let asked = match write.kind {
            DocumentWriteKind::Save => Asked::Save,
            DocumentWriteKind::SaveAs => Asked::SaveAs,
            DocumentWriteKind::Copy => Asked::Copy,
        };
        let name = file_name(write.path);
        let out = self.0.saves.borrow_mut().send(write.doc, write.revision, name, asked, write.bytes.len(), js_sys::Date::now())?;
        let posted = self.post(name, write.bytes, out.id.as_deref(), out.kind);
        if posted.is_err()
            && let Some(id) = &out.id
        {
            self.0.saves.borrow_mut().not_sent(id);
        }
        posted
    }

    fn post(&self, name: &str, bytes: &[u8], id: Option<&str>, kind: Kind) -> Result<(), String> {
        let kind = match kind {
            Kind::Save => SaveKind::Save,
            Kind::SaveAs => SaveKind::SaveAs,
            Kind::Export => SaveKind::Export,
        };
        self.0.host.post_save_kind(name, bytes, id, kind)
    }

    /// The host's file couldn't be opened. Other files are the user's own business.
    fn open_failed(&self, name: &str, message: &str) {
        if self.0.opening.borrow().as_ref().is_some_and(|(opening, _)| opening == name) {
            self.0.opening.borrow_mut().take();
            self.post_failed(message);
            self.0.settled.set(true);
        }
    }

    /// The context to wake for messages from now on.
    pub fn set_context(&self, ctx: egui::Context) {
        *self.0.ctx.borrow_mut() = Some(ctx);
    }

    /// The app runs: the host can send its file.
    pub fn post_ready(&self) {
        // A packaged build goes by the version it was packaged as.
        let version = option_env!("PHOTOCRAFT_VERSION").unwrap_or(env!("CARGO_PKG_VERSION"));
        if let Err(e) = self.0.host.post_ready(version, false) {
            log::error!("photocraft-web: couldn't tell the host the app is ready: {e}");
        }
    }

    /// The app couldn't start, stopped, or refused a message from the host.
    pub fn post_failed(&self, error: &str) {
        log::warn!("photocraft-web: {error}");
        if let Err(e) = self.0.host.post_failed(error, None) {
            log::error!("photocraft-web: couldn't tell the host: {e}");
        }
    }

    /// Before the app's frame: takes the host's answers, then its files.
    pub fn before_frame(&self, app: &mut PhotocraftApp, ctx: &egui::Context) {
        for id in self.0.answers.take() {
            let stored = self.0.saves.borrow_mut().saved(&id);
            if let Some((doc, revision)) = stored {
                app.confirm_saved(ctx, doc, revision);
            }
        }
        let now = js_sys::Date::now();
        let overdue = self.0.saves.borrow_mut().overdue(now);
        for (id, doc, name) in overdue {
            app.save_not_confirmed(doc, &name);
            if let Err(e) = self.0.host.post_failed("no answer to this save", Some(&id)) {
                log::error!("photocraft-web: couldn't tell the host about save {id}: {e}");
            }
        }
        if let Some(ms) = self.0.saves.borrow().next_due_in(now) {
            ctx.request_repaint_after(std::time::Duration::from_millis(ms as u64 + 1));
        }
        for (name, bytes) in self.0.files.take() {
            let before = app.session.documents().iter().map(|st| st.doc.id).collect();
            *self.0.opening.borrow_mut() = Some((name.clone(), before));
            if let Err(e) = app.open_host_file(&name, &bytes) {
                app.open_failed(&name, &e);
            }
        }
    }

    /// After the app's frame: notices that the host's file has become a document, and reports unsaved changes.
    pub fn after_frame(&self, app: &PhotocraftApp) {
        let opened = self.0.opening.borrow().as_ref().and_then(|(name, before)| {
            let opened = app.session.documents().iter().find(|st| st.path.as_deref() == Some(name.as_str()) && !before.contains(&st.doc.id));
            opened.map(|st| (st.doc.id, name.clone()))
        });
        if let Some((doc, name)) = opened {
            self.0.opening.borrow_mut().take();
            self.0.saves.borrow_mut().opened(doc, &name);
            self.0.settled.set(true);
        }
        let dirty = app.has_unsaved_work();
        // The first report answers the host's file, so an early "nothing is unsaved" would hide that it failed.
        if dirty || self.0.settled.get() {
            self.0.host.post_dirty(dirty);
        }
    }
}

/// The last component of `path`: the host has no folders.
fn file_name(path: &str) -> &str {
    path.rsplit(['/', '\\']).next().filter(|name| !name.is_empty()).unwrap_or(APP)
}
