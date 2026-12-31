//! `window.photocraft` for the page hosting the app (`crate::host`), as promises, in the shape every Craft web build
//! shares (`craft-web-api`):
//!
//! - `execute(command, params)`: a command, as its menu item runs it (`file.save`, `prefs.set`);
//! - `uiInspect()`: the open documents, `{documents: [{title, dirty, active}]}`;
//! - `request("ui.state")`: `{dialog}`, which names the question a save waits for, or is `null`.
//!
//! The browser calls in between frames; the calls wait here until the shell has the app at hand ([`Calls::answer`]).

use std::cell::RefCell;
use std::rc::{Rc, Weak};
use std::sync::mpsc::Sender;

use craft_web_api::methods::Methods;
use craft_web_api::page::{PageApi, Request, reply};
use photocraft_ui_egui::PhotocraftApp;
use serde_json::{Value, json};

struct Call {
    method: String,
    params: Value,
    reply: Sender<Value>,
    /// Gone once the page was told that the call timed out: then it must not run any more.
    wanted: Weak<()>,
}

/// The page's calls the app hasn't answered.
#[derive(Clone, Default)]
pub struct Calls(Rc<RefCell<Vec<Call>>>);

impl Calls {
    /// Installs `window.photocraft`; calls wake `ctx`.
    pub fn install(ctx: egui::Context) -> Self {
        let calls = Self::default();
        let queue = calls.clone();
        let request: Request = Rc::new(move |method, params| {
            let (sender, answer) = std::sync::mpsc::channel();
            let waiting = Rc::new(());
            queue.0.borrow_mut().push(Call { method, params, reply: sender, wanted: Rc::downgrade(&waiting) });
            ctx.request_repaint();
            Box::pin(async move {
                let _waiting = waiting;
                reply(answer).await
            })
        });
        let methods = Methods { execute: Some("engine.execute"), ui_inspect: Some("ui.inspect"), ..Methods::NONE };
        if let Err(e) = Rc::new(PageApi::new("photocraft", methods, request)).install() {
            log::error!("photocraft-web: window.photocraft isn't available: {e:?}");
        }
        calls
    }

    /// Runs the waiting calls.
    pub fn answer(&self, app: &mut PhotocraftApp, ctx: &egui::Context) {
        for call in self.0.take() {
            if call.wanted.strong_count() == 0 {
                continue;
            }
            let answer = match run(app, ctx, &call.method, &call.params) {
                Ok(result) => json!({"ok": true, "result": result}),
                Err(error) => json!({"ok": false, "error": error}),
            };
            // The page may have stopped waiting while the call ran.
            let _ = call.reply.send(answer);
        }
    }
}

fn run(app: &mut PhotocraftApp, ctx: &egui::Context, method: &str, params: &Value) -> Result<Value, String> {
    match method {
        "engine.execute" => {
            let command = params.get("command").and_then(Value::as_str).ok_or("engine.execute needs a `command`")?;
            let given = params.get("params").filter(|given| given.is_object()).cloned().unwrap_or_else(|| json!({}));
            photocraft_ui_egui::menus::invoke(app, ctx, command, given)
        }
        "ui.inspect" => {
            let active = app.session.active().map(|st| st.doc.id);
            let documents: Vec<Value> =
                app.session.documents().iter().map(|st| json!({"title": st.doc.name, "dirty": st.is_dirty(), "active": Some(st.doc.id) == active})).collect();
            Ok(json!({"documents": documents}))
        }
        "ui.state" => Ok(json!({"dialog": app.save_options_open().then_some("saveOptions")})),
        _ => Err(format!("unknown method {method}")),
    }
}
