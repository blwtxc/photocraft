//! What the bridge (`crate::host`) knows about the files it handed the page hosting PhotoCraft, kept apart from the
//! browser so native tests cover it.
//!
//! The host opens one file and stores what PhotoCraft hands back as one of three kinds: a **save** over that file, a
//! **save as** (a new file, which becomes the document's), or an **export** (a copy beside it). Which one a write is
//! follows from the document that owns the host's file, not from the document's own path: a Save As the host refused
//! leaves the path at the new name while the host still has only the old file.
//!
//! A host that confirms saves (`?save=managed`) gets each document save with an `id` and answers `saved` with it once
//! the file is stored; until then the document keeps its unsaved changes. It says nothing about a save it refused, so
//! one that stays unanswered is reported after a while. A late answer still counts.
//!
//! The idea of confirmed saves and of a tracked host file comes from FigCraft's `host_saves.rs`.

/// How long a save waits for the host's answer before the user hears about it, plus the time its bytes take at
/// [`UPLOAD_BYTES_PER_MS`].
const ANSWER_MS: f64 = 30_000.0;
/// The slowest upload waited for: 64 KiB a second.
const UPLOAD_BYTES_PER_MS: f64 = 65.536;
/// The most unanswered saves remembered; the oldest go first.
const MAX_PENDING: usize = 64;

/// What the host stores a file as.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Save,
    SaveAs,
    Export,
}

/// Which command wrote a document's file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Asked {
    Save,
    SaveAs,
    Copy,
}

/// A document's file about to go to the host.
#[derive(Debug, PartialEq, Eq)]
pub struct Outgoing {
    pub kind: Kind,
    /// The id the host answers; `None` when nobody waits for an answer.
    pub id: Option<String>,
}

/// A save the host hasn't answered.
#[derive(Debug)]
struct Pending<D> {
    id: String,
    doc: D,
    revision: u64,
    name: String,
    kind: Kind,
    /// When the user hears that no answer came, in the caller's clock (milliseconds).
    due_ms: f64,
    /// The user heard.
    reported: bool,
}

/// The host's file and the saves on their way. `D` identifies a document.
#[derive(Debug)]
pub struct HostSaves<D> {
    /// The host answers saves (`?save=managed`).
    managed: bool,
    /// The document that owns the host's file, and the name it goes by here.
    file: Option<(D, String)>,
    pending: Vec<Pending<D>>,
    next_id: u64,
}

impl<D: Copy + PartialEq> HostSaves<D> {
    pub fn new(managed: bool) -> Self {
        Self { managed, file: None, pending: Vec::new(), next_id: 1 }
    }

    /// The host's file opened as `doc`. Answers to saves of an earlier file mean nothing any more.
    pub fn opened(&mut self, doc: D, name: &str) {
        self.file = Some((doc, name.to_owned()));
        self.pending.clear();
    }

    /// How the host stores `name`, written by `asked` for `doc`.
    fn kind(&self, doc: D, name: &str, asked: Asked) -> Kind {
        match (&self.file, asked) {
            (_, Asked::Copy) => Kind::Export,
            // The host has no file yet: the first one saved becomes it.
            (None, _) => Kind::SaveAs,
            // Another document never touches the host's file, not even under the same name.
            (Some((owner, _)), _) if *owner != doc => Kind::Export,
            (Some((_, file)), Asked::Save) if file == name => Kind::Save,
            // Save As, or a Save that had to change the format.
            _ => Kind::SaveAs,
        }
    }

    /// Notes a document's file of `len` bytes going to the host at `now_ms`. Fails while a Save As of the document is
    /// still on its way: until the host answers, nobody knows which file the document has.
    pub fn send(&mut self, doc: D, revision: u64, name: &str, asked: Asked, len: usize, now_ms: f64) -> Result<Outgoing, String> {
        let kind = self.kind(doc, name, asked);
        if asked == Asked::Copy {
            return Ok(Outgoing { kind, id: None });
        }
        if self.pending.iter().any(|p| p.doc == doc && p.kind == Kind::SaveAs && !p.reported) {
            return Err("the previous save is still under way; try again in a moment".into());
        }
        if !self.managed {
            // Handed over is stored.
            self.stored(doc, name, kind);
            return Ok(Outgoing { kind, id: None });
        }
        let id = format!("save-{}", self.next_id);
        self.next_id = self.next_id.saturating_add(1);
        if self.pending.len() >= MAX_PENDING {
            self.pending.remove(0);
        }
        let due_ms = now_ms + ANSWER_MS + len as f64 / UPLOAD_BYTES_PER_MS;
        self.pending.push(Pending { id: id.clone(), doc, revision, name: name.to_owned(), kind, due_ms, reported: false });
        Ok(Outgoing { kind, id: Some(id) })
    }

    /// The save `id` never left: the browser refused to post it.
    pub fn not_sent(&mut self, id: &str) {
        self.pending.retain(|p| p.id != id);
    }

    /// The host stored the save `id`: the document and the revision that is saved now. `None` for an id nobody waits
    /// for (a repeat, a file opened since, one the host made up).
    pub fn saved(&mut self, id: &str) -> Option<(D, u64)> {
        let at = self.pending.iter().position(|p| p.id == id)?;
        let done = self.pending.remove(at);
        // An older save of the same file answered later must not count as the newest.
        let mut index = 0;
        self.pending.retain(|p| {
            let older = index < at;
            index += 1;
            !(older && p.doc == done.doc && p.kind != Kind::SaveAs)
        });
        self.stored(done.doc, &done.name, done.kind);
        Some((done.doc, done.revision))
    }

    fn stored(&mut self, doc: D, name: &str, kind: Kind) {
        if kind == Kind::SaveAs {
            self.file = Some((doc, name.to_owned()));
        }
    }

    /// The saves that have waited too long at `now_ms`, each reported once: id, document and name.
    pub fn overdue(&mut self, now_ms: f64) -> Vec<(String, D, String)> {
        self.pending
            .iter_mut()
            .filter(|p| !p.reported && now_ms >= p.due_ms)
            .map(|p| {
                p.reported = true;
                (p.id.clone(), p.doc, p.name.clone())
            })
            .collect()
    }

    /// The milliseconds until [`Self::overdue`] has something to say.
    pub fn next_due_in(&self, now_ms: f64) -> Option<f64> {
        self.pending.iter().filter(|p| !p.reported).map(|p| (p.due_ms - now_ms).max(0.0)).reduce(f64::min)
    }
}

/// The host's own name from `?hostName=`, for the interface: one short line, or `None` when it has no text.
pub fn host_name(raw: &str) -> Option<String> {
    let name: String = raw.chars().filter(|c| !c.is_control()).collect::<String>().trim().chars().take(40).collect();
    (!name.is_empty()).then_some(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOSTED: u32 = 1;
    const OTHER: u32 = 2;

    fn hosting(name: &str) -> HostSaves<u32> {
        let mut saves = HostSaves::new(true);
        saves.opened(HOSTED, name);
        saves
    }

    /// Sends a save and returns its kind and id.
    fn send(saves: &mut HostSaves<u32>, doc: u32, revision: u64, name: &str, asked: Asked) -> (Kind, String) {
        let out = saves.send(doc, revision, name, asked, 0, 0.0).unwrap();
        (out.kind, out.id.unwrap())
    }

    #[test]
    fn a_save_overwrites_only_the_file_the_host_opened() {
        let mut saves = hosting("photo.psd");
        assert_eq!(send(&mut saves, HOSTED, 1, "photo.psd", Asked::Save).0, Kind::Save);
        assert_eq!(send(&mut saves, OTHER, 1, "photo.psd", Asked::Save).0, Kind::Export, "another document of the same name");
        assert_eq!(send(&mut saves, HOSTED, 2, "photo.psd", Asked::SaveAs).0, Kind::SaveAs, "Save As under the same name is a new file");
    }

    #[test]
    fn a_format_change_becomes_the_document_only_once_it_is_stored() {
        let mut saves = hosting("photo.jpg");
        let (kind, _refused) = send(&mut saves, HOSTED, 1, "photo.psd", Asked::Save);
        assert_eq!(kind, Kind::SaveAs);
        assert_eq!(saves.overdue(f64::MAX).len(), 1);
        // The document goes by the new name now, but the host has only the old file.
        let (kind, id) = send(&mut saves, HOSTED, 1, "photo.psd", Asked::Save);
        assert_eq!(kind, Kind::SaveAs, "a refused Save As stays one");
        assert_eq!(saves.saved(&id), Some((HOSTED, 1)));
        assert_eq!(send(&mut saves, HOSTED, 2, "photo.psd", Asked::Save).0, Kind::Save);
    }

    #[test]
    fn a_save_waits_for_the_save_as_before_it() {
        let mut saves = hosting("photo.jpg");
        let (_, id) = send(&mut saves, HOSTED, 1, "photo.psd", Asked::SaveAs);
        assert!(saves.send(HOSTED, 2, "photo.psd", Asked::Save, 0, 0.0).is_err());
        assert!(saves.send(HOSTED, 2, "photo.png", Asked::Copy, 0, 0.0).is_ok(), "a copy doesn't depend on it");
        saves.saved(&id);
        assert!(saves.send(HOSTED, 2, "photo.psd", Asked::Save, 0, 0.0).is_ok());
    }

    #[test]
    fn a_save_as_that_never_left_blocks_nothing() {
        let mut saves = hosting("photo.jpg");
        let (_, id) = send(&mut saves, HOSTED, 1, "photo.psd", Asked::SaveAs);
        saves.not_sent(&id);
        assert_eq!(send(&mut saves, HOSTED, 1, "photo.psd", Asked::Save).0, Kind::SaveAs, "the host still has only the old file");
    }

    #[test]
    fn copies_are_exports_nobody_waits_for() {
        let mut saves = hosting("photo.psd");
        let copy = saves.send(HOSTED, 1, "photo.psd", Asked::Copy, 0, 0.0).unwrap();
        assert_eq!(copy, Outgoing { kind: Kind::Export, id: None });
        assert_eq!(saves.next_due_in(0.0), None);
    }

    #[test]
    fn answers_nobody_waits_for_are_ignored() {
        let mut saves = hosting("photo.psd");
        let (_, id) = send(&mut saves, HOSTED, 1, "photo.psd", Asked::Save);
        assert_eq!(saves.saved("made up"), None);
        assert_eq!(saves.saved(&id), Some((HOSTED, 1)));
        assert_eq!(saves.saved(&id), None, "a repeat");
        let (_, id) = send(&mut saves, HOSTED, 2, "photo.psd", Asked::Save);
        saves.opened(OTHER, "next.psd");
        assert_eq!(saves.saved(&id), None, "the host opened another file since");
    }

    #[test]
    fn an_older_save_answered_after_a_newer_one_changes_nothing() {
        let mut saves = hosting("photo.psd");
        let (_, older) = send(&mut saves, HOSTED, 1, "photo.psd", Asked::Save);
        let (_, newer) = send(&mut saves, HOSTED, 2, "photo.psd", Asked::Save);
        assert_eq!(saves.saved(&newer), Some((HOSTED, 2)));
        assert_eq!(saves.saved(&older), None);
    }

    #[test]
    fn an_unanswered_save_is_reported_once_and_may_still_be_confirmed() {
        let mut saves = hosting("photo.psd");
        let (_, id) = send(&mut saves, HOSTED, 1, "photo.psd", Asked::Save);
        assert!(saves.overdue(0.0).is_empty());
        let due = saves.next_due_in(0.0).unwrap();
        assert_eq!(saves.overdue(due), vec![(id.clone(), HOSTED, "photo.psd".to_owned())]);
        assert!(saves.overdue(f64::MAX).is_empty());
        assert_eq!(saves.saved(&id), Some((HOSTED, 1)), "late, but stored");
    }

    #[test]
    fn a_larger_file_gets_more_time() {
        let mut saves = hosting("photo.psd");
        saves.send(HOSTED, 1, "photo.psd", Asked::Save, 0, 0.0).unwrap();
        let small = saves.next_due_in(0.0).unwrap();
        let mut saves = hosting("photo.psd");
        saves.send(HOSTED, 1, "photo.psd", Asked::Save, 100 << 20, 0.0).unwrap();
        assert!(saves.next_due_in(0.0).unwrap() > small);
    }

    #[test]
    fn a_host_that_does_not_confirm_has_the_file_once_it_is_handed_over() {
        let mut saves = HostSaves::new(false);
        let first = saves.send(HOSTED, 1, "new.psd", Asked::Save, 0, 0.0).unwrap();
        assert_eq!(first, Outgoing { kind: Kind::SaveAs, id: None }, "no file yet: the first save makes it");
        assert_eq!(saves.send(HOSTED, 2, "new.psd", Asked::Save, 0, 0.0).unwrap().kind, Kind::Save);
    }

    #[test]
    fn the_host_name_is_one_short_line() {
        assert_eq!(host_name(" Lime\ndoc ").as_deref(), Some("Limedoc"));
        assert_eq!(host_name(" \n "), None);
        assert!(host_name(&"x".repeat(500)).unwrap().len() < 100);
    }
}
