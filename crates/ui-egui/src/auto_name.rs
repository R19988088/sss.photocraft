//! Automatic names for new documents: `sp_<YYYYMMDD><NN>` — the local date, then the number of
//! that day's new document (01 is the first of the day, 05 the fifth). The sequence is kept in
//! the preferences per day, so it survives a restart, and it also steps past any `sp_<day><NN>`
//! already in the save folder or held by an open document, so a new name never collides.

use std::path::{Path, PathBuf};

use chrono::{Datelike, Local, NaiveDate};

use crate::PhotocraftApp;

/// `YYYYMMDD` in the local time zone, the day part of an automatic name.
pub fn day_stamp(date: NaiveDate) -> String {
    format!("{:04}{:02}{:02}", date.year(), date.month(), date.day())
}

/// The automatic name for `seq` on `day` (`YYYYMMDD`): at least two digits, wider past 99.
pub fn sp_name(day: &str, seq: u32) -> String {
    format!("sp_{day}{seq:02}")
}

/// The sequence number of `file_name` (with or without an extension) when it is one of `day`'s
/// automatic names.
pub fn sp_seq(day: &str, file_name: &str) -> Option<u32> {
    let stem = file_name.rsplit_once('.').map_or(file_name, |(s, _)| s);
    let rest = stem.strip_prefix("sp_")?.strip_prefix(day)?;
    (rest.len() >= 2 && rest.bytes().all(|b| b.is_ascii_digit())).then(|| rest.parse().ok()).flatten()
}

/// The highest sequence number among `day`'s `sp_` files in `dir`, or 0 when there are none (or
/// the folder can't be read).
pub fn max_seq_in_dir(dir: &Path, day: &str) -> u32 {
    let Ok(entries) = std::fs::read_dir(dir) else { return 0 };
    entries.flatten().filter_map(|e| sp_seq(day, &e.file_name().to_string_lossy())).max().unwrap_or(0)
}

/// The next sequence number for `day`: the stored counter (1 on a new day), or one past the
/// highest file in the folder — whichever is later.
pub fn next_seq(stored_day: &str, stored_next: u32, day: &str, dir_max: u32) -> u32 {
    let stored = if stored_day == day { stored_next.max(1) } else { 1 };
    stored.max(dir_max.saturating_add(1))
}

impl PhotocraftApp {
    /// The local day (`YYYYMMDD`) automatic names use; tests can pin it.
    pub(crate) fn auto_name_day(&self) -> String {
        self.auto_name_day_override.clone().unwrap_or_else(|| day_stamp(Local::now().date_naive()))
    }

    /// The folder a new document's first save starts in (the most recent file's), whose files an
    /// automatic name must not repeat.
    fn auto_name_dir(&self) -> Option<PathBuf> {
        crate::file_dialog::last_used_dir(&self.ui.recent_files).map(PathBuf::from)
    }

    fn auto_name_seq(&self, day: &str) -> u32 {
        let fh = &self.session.prefs().file_handling;
        let dir_max = self.auto_name_dir().map(|d| max_seq_in_dir(&d, day)).unwrap_or(0);
        let mut seq = next_seq(&fh.auto_name_date, fh.auto_name_next, day, dir_max);
        // A name an open document already holds is stepped past too.
        while self.session.documents().iter().any(|st| {
            let stem = Path::new(&st.doc.name).file_stem().and_then(|s| s.to_str()).unwrap_or(st.doc.name.as_str());
            stem == sp_name(day, seq)
        }) {
            seq += 1;
        }
        seq
    }

    /// The automatic name the next new document would get, without taking it (the New Document
    /// dialog shows it; cancelling leaves the counter alone).
    pub(crate) fn peek_auto_name(&self) -> String {
        let day = self.auto_name_day();
        sp_name(&day, self.auto_name_seq(&day))
    }

    /// Take the next automatic name and advance the day's counter.
    pub(crate) fn take_auto_name(&mut self) -> String {
        let day = self.auto_name_day();
        let seq = self.auto_name_seq(&day);
        let name = sp_name(&day, seq);
        let next = seq + 1;
        self.session.prefs.edit(|p| {
            p.file_handling.auto_name_date = day;
            p.file_handling.auto_name_next = next;
        });
        name
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_carry_the_day_and_daily_sequence() {
        assert_eq!(day_stamp(NaiveDate::from_ymd_opt(2027, 1, 1).unwrap()), "20270101");
        assert_eq!(sp_name("20270101", 5), "sp_2027010105");
        assert_eq!(sp_name("20270101", 1), "sp_2027010101");
        assert_eq!(sp_name("20270101", 100), "sp_20270101100");
        assert_eq!(sp_seq("20270101", "sp_2027010105.tif"), Some(5));
        assert_eq!(sp_seq("20270101", "sp_2027010105"), Some(5));
        assert_eq!(sp_seq("20270101", "sp_2027010104.sssp"), Some(4));
        assert_eq!(sp_seq("20270102", "sp_2027010105.tif"), None);
        assert_eq!(sp_seq("20270101", "sp_202701010"), None, "one digit is not an automatic name");
        assert_eq!(sp_seq("20270101", "sp_20270101x5.tif"), None);
    }

    #[test]
    fn sequence_continues_on_the_same_day_and_resets_on_a_new_one() {
        assert_eq!(next_seq("20270101", 5, "20270101", 0), 5);
        assert_eq!(next_seq("20270101", 5, "20270102", 0), 1);
        assert_eq!(next_seq("", 0, "20270101", 0), 1);
        // A file already in the folder wins over a stale counter.
        assert_eq!(next_seq("20270101", 2, "20270101", 4), 5);
        assert_eq!(next_seq("20270101", 9, "20270101", 4), 9);
    }

    #[test]
    fn folder_scan_reads_only_that_days_names() {
        let dir = std::env::temp_dir().join(format!("photocraft-auto-name-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for name in ["sp_2027010101.tif", "sp_2027010103.sssp", "sp_2027010102", "sp_2027010209.tif", "other.tif", "sp_2027010101x.tif"] {
            std::fs::write(dir.join(name), b"x").unwrap();
        }
        assert_eq!(max_seq_in_dir(&dir, "20270101"), 3);
        assert_eq!(max_seq_in_dir(&dir, "20270102"), 9);
        assert_eq!(max_seq_in_dir(&dir, "20270103"), 0);
        assert_eq!(max_seq_in_dir(&dir.join("missing"), "20270101"), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_new_document_dialog_takes_the_name_only_when_create_creates_it() {
        let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), crate::Services::default());
        app.auto_name_day_override = Some("20270101".into());
        // The dialog shows the automatic name; cancelling leaves the counter alone.
        let fields = app.new_document_fields();
        assert_eq!(fields["name"], "sp_2027010101");
        app.ui.open_dialog(crate::state::DialogKind::NewDocument, fields);
        let id = app.ui.dialogs.last().unwrap().id;
        crate::dialogs::cancel(&mut app, id).unwrap();
        assert_eq!(app.peek_auto_name(), "sp_2027010101");
        // Create takes it.
        let fields = app.new_document_fields();
        app.ui.open_dialog(crate::state::DialogKind::NewDocument, fields);
        let id = app.ui.dialogs.last().unwrap().id;
        crate::dialogs::confirm(&mut app, id).unwrap();
        assert_eq!(app.session.active().unwrap().doc.name, "sp_2027010101");
        // A name the user typed replaces the automatic one and doesn't use up a number.
        let mut fields = app.new_document_fields();
        assert_eq!(fields["name"], "sp_2027010102");
        fields.insert("name".into(), serde_json::json!("海报"));
        app.ui.open_dialog(crate::state::DialogKind::NewDocument, fields);
        let id = app.ui.dialogs.last().unwrap().id;
        crate::dialogs::confirm(&mut app, id).unwrap();
        assert_eq!(app.session.active().unwrap().doc.name, "海报");
        assert_eq!(app.peek_auto_name(), "sp_2027010102");
    }

    #[test]
    fn new_documents_take_consecutive_names_and_keep_them_across_restarts() {
        let services = || crate::Services::default();
        let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), services());
        app.auto_name_day_override = Some("20270101".into());
        assert_eq!(app.peek_auto_name(), "sp_2027010101");
        app.run("file.new", serde_json::json!({"width": 4, "height": 4})).unwrap();
        assert_eq!(app.session.active().unwrap().doc.name, "sp_2027010101");
        // Peeking again shows the next one; a cancelled dialog does not take it.
        assert_eq!(app.peek_auto_name(), "sp_2027010102");
        app.run("file.new", serde_json::json!({"width": 4, "height": 4, "name": "Poster"})).unwrap();
        assert_eq!(app.session.active().unwrap().doc.name, "Poster");
        app.run("file.new", serde_json::json!({"width": 4, "height": 4})).unwrap();
        assert_eq!(app.session.active().unwrap().doc.name, "sp_2027010102");
        // The counter lives in the preferences, so a restart the same day continues it.
        let mut restarted = PhotocraftApp::new(photocraft_engine::Session::new(), services());
        restarted.session.load_prefs_json(&app.session.prefs_to_json()).unwrap();
        restarted.auto_name_day_override = Some("20270101".into());
        restarted.run("file.new", serde_json::json!({"width": 4, "height": 4})).unwrap();
        assert_eq!(restarted.session.active().unwrap().doc.name, "sp_2027010103");
        // The next day starts again at 01.
        restarted.auto_name_day_override = Some("20270102".into());
        restarted.run("file.new", serde_json::json!({"width": 4, "height": 4})).unwrap();
        assert_eq!(restarted.session.active().unwrap().doc.name, "sp_2027010201");
    }
}
