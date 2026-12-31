//! The app inside a page that keeps its files (the web build's host mode): the platform learns which command wrote a
//! document's file, and the document is saved only once the platform says so.

use crate::{DocumentWrite, DocumentWriteKind, PhotocraftApp, Services, menus};
use photocraft_engine::Session;
use serde_json::{Value, json};
use std::{cell::RefCell, rc::Rc};

/// What the page received: documents through `write_document`, everything else through `write`.
#[derive(Default)]
struct Page {
    documents: Vec<(DocumentWriteKind, String, u64)>,
    exports: Vec<String>,
    refused: Vec<String>,
}

/// An app hosted by a page called "Shelf" that answers saves later, with `name` opened from it.
fn hosted(name: &str, bytes: &[u8]) -> (Box<PhotocraftApp>, Rc<RefCell<Page>>) {
    let page: Rc<RefCell<Page>> = Rc::default();
    let (documents, exports, refused) = (page.clone(), page.clone(), page.clone());
    let mut app = PhotocraftApp::new(
        Session::new(),
        Services {
            import: Some(Box::new(|name, bytes, opts| {
                photocraft_io::import_with_options(name, bytes, opts).map(|r| (r.document, r.warnings)).map_err(|e| e.to_string())
            })),
            export: Some(Box::new(|doc, path, _| {
                photocraft_io::export(doc, path, &Default::default()).map(|r| (r.bytes, r.warnings)).map_err(|e| e.to_string())
            })),
            write: Some(Box::new(move |path, _| {
                exports.borrow_mut().exports.push(path.to_owned());
                Ok(())
            })),
            write_document: Some(Box::new(move |write: DocumentWrite<'_>| {
                documents.borrow_mut().documents.push((write.kind, write.path.to_owned(), write.revision));
                Ok(())
            })),
            write_unconfirmed: true,
            write_answered: true,
            export_destination: Some("Shelf".into()),
            open_failed: Some(Box::new(move |name, _| refused.borrow_mut().refused.push(name.to_owned()))),
            ..Default::default()
        },
    );
    if let Err(e) = app.open_host_file(name, bytes) {
        app.open_failed(name, &e);
    }
    (app, page)
}

/// A small layered file in the format of `name`.
fn file(name: &str) -> Vec<u8> {
    let mut app = PhotocraftApp::new(Session::new(), Services::default());
    app.run("file.new", json!({"width": 4, "height": 4})).unwrap();
    app.run("layer.new.layer", json!({})).unwrap();
    photocraft_io::export(&app.session.active().unwrap().doc, name, &Default::default()).unwrap().bytes
}

/// A change to the document, made as from the menu. Without a name New Layer would only open its dialog.
fn add_layer(app: &mut PhotocraftApp) {
    run(app, "layer.new.layer", json!({"name": "Added"}));
}

fn run(app: &mut PhotocraftApp, id: &str, params: Value) {
    let ctx = app.ctx().clone();
    menus::invoke(app, &ctx, id, params).unwrap();
}

#[test]
fn a_save_is_confirmed_by_the_page_and_keeps_later_edits_unsaved() {
    let (mut app, page) = hosted("art.psd", &file("art.psd"));
    let ctx = app.ctx().clone();
    assert!(!app.has_unsaved_work(), "as the page sent it");
    add_layer(&mut app);
    run(&mut app, "file.save", json!({}));
    let (kind, name, revision) = page.borrow().documents[0].clone();
    assert_eq!((kind, name.as_str()), (DocumentWriteKind::Save, "art.psd"), "saved over the page's file without asking for a name");
    assert!(app.has_unsaved_work(), "handed over is not stored");

    let doc = app.session.active().unwrap().doc.id;
    add_layer(&mut app);
    app.confirm_saved(&ctx, doc, revision);
    assert!(app.has_unsaved_work(), "the layer added since isn't in the stored file");
    run(&mut app, "file.save", json!({}));
    let revision = page.borrow().documents[1].2;
    app.confirm_saved(&ctx, doc, revision);
    assert!(!app.has_unsaved_work());
}

#[test]
fn the_page_can_tell_save_as_from_a_save() {
    let (mut app, page) = hosted("art.psd", &file("art.psd"));
    run(&mut app, "file.saveAs", json!({"path": "art.psd"}));
    run(&mut app, "file.save", json!({}));
    let kinds: Vec<_> = page.borrow().documents.iter().map(|(kind, ..)| *kind).collect();
    assert_eq!(kinds, [DocumentWriteKind::SaveAs, DocumentWriteKind::Save], "Save As under the document's own name too");
}

#[test]
fn save_a_copy_reaches_the_page_as_an_export() {
    let (mut app, page) = hosted("art.psd", &file("art.psd"));
    add_layer(&mut app);
    app.replay_save("file.saveACopy", &json!({"path": "copy.psd"})).unwrap();
    assert_eq!(page.borrow().exports, ["copy.psd"]);
    assert!(page.borrow().documents.is_empty());
    assert!(app.ui.status.contains("Shelf"), "sent, not stored yet: {}", app.ui.status);
    assert_eq!(app.session.active().unwrap().path.as_deref(), Some("art.psd"));
    assert!(app.has_unsaved_work(), "a copy saves nothing");
}

#[test]
fn an_export_is_no_document_write_and_names_the_page() {
    let (mut app, page) = hosted("art.psd", &file("art.psd"));
    add_layer(&mut app);
    crate::export_dialog::replay(&mut app, &json!({"path": "art.png", "format": "png"})).unwrap();
    assert_eq!(page.borrow().exports, ["art.png"]);
    assert!(page.borrow().documents.is_empty());
    assert!(app.ui.status.contains("Shelf"), "{}", app.ui.status);
    assert_eq!(app.session.active().unwrap().path.as_deref(), Some("art.psd"));
    assert!(app.has_unsaved_work(), "exporting saves nothing");
}

#[test]
fn an_export_with_warnings_is_only_sent_too() {
    let (mut app, _) = hosted("art.psd", &file("art.psd"));
    app.services.export = Some(Box::new(|_, _, _| Ok((vec![0], vec!["Layers were flattened".into()]))));
    app.replay_save("file.saveACopy", &json!({"path": "copy.png"})).unwrap();
    assert!(app.ui.status.contains("Shelf") && app.ui.status.contains("flattened"), "{}", app.ui.status);
}

#[test]
fn save_a_copy_needs_no_file_system_where_a_page_keeps_the_files() {
    let (mut app, _) = hosted("art.psd", &file("art.psd"));
    let without_files = |app: &PhotocraftApp| crate::view_cmds::is_enabled_with_engine(app, "file.saveACopy", || false);
    assert_eq!(without_files(&app), Some(true));
    app.services.export_destination = None;
    assert_eq!(without_files(&app), Some(false));
}

#[test]
fn the_export_menu_names_the_page_only_when_one_keeps_the_files() {
    let submenu =
        |app: &PhotocraftApp| menus::menu_rows(app).into_iter().find(|row| row.command.id == "file.export.exportAs").map(|row| row.path[1].clone()).unwrap();
    let (mut app, _) = hosted("art.psd", &file("art.psd"));
    assert!(submenu(&app).contains("Shelf"));
    app.services.export_destination = None;
    assert!(!submenu(&app).contains("Shelf"));
}

#[test]
fn the_page_hears_that_its_file_could_not_be_opened() {
    let (app, page) = hosted("art.psd", b"8BPS and nothing else");
    assert!(app.session.documents().is_empty());
    assert_eq!(page.borrow().refused, ["art.psd"]);
}

#[test]
fn the_pages_files_are_not_listed_as_recent() {
    let (mut app, _) = hosted("art.psd", &file("art.psd"));
    run(&mut app, "file.save", json!({}));
    assert!(app.ui.recent_files.is_empty(), "their names open nothing");
}
