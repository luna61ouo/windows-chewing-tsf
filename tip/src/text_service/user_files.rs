// SPDX-License-Identifier: GPL-3.0-or-later

//! Notices when another program (the word library window, a sync tool) rewrote the user's
//! words. libchewing keeps its own copy of user_dict.csv and writes all of it back whenever
//! it learns something, which would drop words added there in the meantime.

use std::path::PathBuf;
use std::time::SystemTime;

use chewing::SearchPath;
use chewing_tip_core::english_words;

#[derive(Default)]
pub(super) struct UserFiles(Vec<(PathBuf, Option<SystemTime>)>);

impl UserFiles {
    /// Call before reading the files, so a write in between is noticed later.
    pub(super) fn locate() -> UserFiles {
        let sp = SearchPath::from_env();
        let in_user_dir = |name: &str| sp.user_datadir().map(|dir| dir.join(name));
        let mut files = UserFiles(
            [
                sp.user_file_path("user_dict.csv"),
                in_user_dir(english_words::FILENAME),
                in_user_dir(english_words::LEARNED_FILENAME),
            ]
            .into_iter()
            .flatten()
            .map(|path| (path, None))
            .collect(),
        );
        files.mark_seen();
        files
    }

    pub(super) fn changed(&self) -> bool {
        self.0.iter().any(|(path, seen)| modified(path) != *seen)
    }

    pub(super) fn mark_seen(&mut self) {
        for (path, seen) in &mut self.0 {
            *seen = modified(path);
        }
    }
}

fn modified(path: &PathBuf) -> Option<SystemTime> {
    path.metadata().and_then(|m| m.modified()).ok()
}
