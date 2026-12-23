// SPDX-License-Identifier: GPL-3.0-or-later

//! Two folders pretending to be two computers, syncing through the real GitHub.
//! Runs only with SYNC_TOKEN_FILE (a stored sign-in) and SYNC_TEST_REPO (an empty private
//! repository the app may use, e.g. `me/luna-ime-sync-test`); does nothing otherwise.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::{env, fs, thread};

use super::*;

struct FileSecret(PathBuf);
impl Secret for FileSecret {
    fn load(&self) -> Option<String> {
        fs::read_to_string(&self.0).ok()
    }
    fn save(&self, s: &str) -> Result<(), String> {
        fs::write(&self.0, s).map_err(|e| e.to_string())
    }
    fn clear(&self) {}
}
impl Syncer {
    /// Binds with the stored sign-in, skipping the pages on GitHub.
    fn live_bind(&self, keep_here: bool) -> Result<(), Error> {
        let token = self.token()?;
        let account = self.github.account(&token)?;
        let place = self
            .github
            .find_place(&token, &account)?
            .0
            .ok_or(Error::NoPlace)?;
        assert_eq!(
            place.name,
            env::var("SYNC_TEST_REPO").expect("SYNC_TEST_REPO")
        );
        self.bind(&account, &place, &token, keep_here)
    }
}

struct Pc {
    dir: PathBuf,
    sync: Arc<Syncer>,
}
fn pc(root: &Path, name: &str, secret: &Path) -> Pc {
    let dir = root.join(name);
    fs::create_dir_all(&dir).unwrap();
    let sync = Syncer::new(
        dir.clone(),
        |t| t.get("cand_per_page").is_none_or(|v| v.is_integer()),
        root.join(format!("{name}-state")),
        name.into(),
        Box::new(FileSecret(secret.into())),
    );
    Pc {
        dir,
        sync: Arc::new(sync),
    }
}
impl Pc {
    fn put(&self, f: &str, s: &str) {
        fs::write(self.dir.join(f), s).unwrap()
    }
    fn get(&self, f: &str) -> String {
        fs::read_to_string(self.dir.join(f)).unwrap_or_default()
    }
    fn words(&self, f: &str) -> Vec<String> {
        let mut v: Vec<_> = self.get(f).lines().map(String::from).collect();
        v.sort();
        v
    }
    fn auto(&self) -> String {
        self.sync
            .run(Asked::Automatically)
            .unwrap_or_else(|e| panic!("{e}"));
        let s = self.sync.status();
        s.last_result
    }
    fn same(&self, o: &Pc) {
        for f in ["english_words.txt", "user_dict.csv"] {
            assert_eq!(self.words(f), o.words(f), "{f}")
        }
    }
}

#[test]
fn two_computers() {
    let Ok(secret) = env::var("SYNC_TOKEN_FILE") else {
        return;
    };
    let secret = PathBuf::from(secret);
    let root = tempfile::tempdir().unwrap();
    let (a, b) = (pc(root.path(), "A", &secret), pc(root.path(), "B", &secret));

    a.put("tsf_config.toml", "cand_per_page = 9\nfont_size = 16\nms_style_symbols = true\n[[keybind]]\nkey = \"Ctrl+F12\"\n");
    a.put("english_words.txt", "Strinova\nFORMOVA\n");
    a.put("user_dict.csv", "露娜,ㄌㄨˋ ㄋㄚˋ,0\n");
    b.put(
        "tsf_config.toml",
        "cand_per_page = 5\nfont_size = 24\nms_style_symbols = true\n",
    );
    b.put("english_words.txt", "formova\nMegavac\n");
    b.put("user_dict.csv", "泡殼,ㄆㄠˋ ㄎㄜˊ,10\n");

    // The first computer: nothing on GitHub yet.
    a.sync.live_bind(true).unwrap();
    // The second one takes the settings from GitHub; words from both sides are kept.
    b.sync.live_bind(false).unwrap();
    a.auto();
    a.same(&b);
    assert_eq!(
        a.words("english_words.txt"),
        ["FORMOVA", "Megavac", "Strinova"]
    );
    assert!(
        b.get("tsf_config.toml").contains("cand_per_page = 9")
            && b.get("tsf_config.toml").contains("font_size = 24"),
        "{}",
        b.get("tsf_config.toml")
    );
    assert!(b.get("tsf_config.toml").contains("Ctrl+F12"));
    assert_eq!(a.auto(), "兩邊一樣");
    assert_eq!(b.auto(), "兩邊一樣");

    // Different changes on each.
    a.put(
        "tsf_config.toml",
        &a.get("tsf_config.toml")
            .replace("cand_per_page = 9", "cand_per_page = 7"),
    );
    a.put(
        "english_words.txt",
        &a.get("english_words.txt").replace("Strinova\n", ""),
    );
    b.put(
        "user_dict.csv",
        &format!("{}邁雅,ㄇㄞˋ ㄧㄚˇ,0\n", b.get("user_dict.csv")),
    );
    a.auto();
    b.auto();
    a.auto();
    a.same(&b);
    assert_eq!(b.words("english_words.txt"), ["FORMOVA", "Megavac"]);
    assert!(b.get("tsf_config.toml").contains("cand_per_page = 7"));
    assert!(a.get("user_dict.csv").contains("邁雅"));

    // Without automatic upload: still downloads, keeps its own until asked.
    b.sync.set_auto_upload(false).unwrap();
    b.put(
        "english_words.txt",
        &format!("{}Quest\n", b.get("english_words.txt")),
    );
    a.put(
        "english_words.txt",
        &format!("{}Pi\n", a.get("english_words.txt")),
    );
    a.auto();
    b.auto();
    assert!(b.get("english_words.txt").contains("Pi"));
    assert_eq!(b.sync.status().not_uploaded, "1 個英文字");
    a.auto();
    assert!(!a.get("english_words.txt").contains("Quest"));
    b.sync.run(Asked::ByUser).unwrap();
    assert_eq!(b.sync.status().not_uploaded, "");
    a.auto();
    a.same(&b);

    // Words only.
    b.sync.set_auto_upload(true).unwrap();
    b.sync.set_include_settings(false).unwrap();
    a.put(
        "tsf_config.toml",
        &a.get("tsf_config.toml")
            .replace("cand_per_page = 7", "cand_per_page = 6"),
    );
    b.put(
        "tsf_config.toml",
        &b.get("tsf_config.toml")
            .replace("ms_style_symbols = true", "ms_style_symbols = false"),
    );
    a.auto();
    b.auto();
    a.auto();
    assert!(b.get("tsf_config.toml").contains("cand_per_page = 7"));
    assert!(a.get("tsf_config.toml").contains("ms_style_symbols = true"));
    b.sync.set_include_settings(true).unwrap();
    b.auto();
    a.auto();
    assert!(b.get("tsf_config.toml").contains("cand_per_page = 6"));
    assert!(
        a.get("tsf_config.toml")
            .contains("ms_style_symbols = false")
    );

    // A lost file comes back instead of deleting everyone's words.
    fs::remove_file(a.dir.join("english_words.txt")).unwrap();
    a.auto();
    b.auto();
    a.same(&b);
    assert!(a.words("english_words.txt").len() >= 4);

    // Both at the same moment: the one GitHub turns down merges again.
    a.put(
        "english_words.txt",
        &format!("{}Alpha\n", a.get("english_words.txt")),
    );
    b.put(
        "english_words.txt",
        &format!("{}Beta\n", b.get("english_words.txt")),
    );
    let (x, y) = (a.sync.clone(), b.sync.clone());
    let (x, y) = (
        thread::spawn(move || x.run(Asked::Automatically)),
        thread::spawn(move || y.run(Asked::Automatically)),
    );
    x.join().unwrap().unwrap();
    y.join().unwrap().unwrap();
    a.auto();
    b.auto();
    a.same(&b);
    assert!(
        a.get("english_words.txt").contains("Alpha") && a.get("english_words.txt").contains("Beta")
    );

    // Unbinding leaves the files alone.
    b.sync.unbind().unwrap();
    assert!(!b.sync.is_set_up() && b.get("english_words.txt").contains("Beta"));
    b.sync.run_quietly(Duration::ZERO);
}
