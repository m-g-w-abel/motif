//! The folder watcher. In a process of its own: each library the unit tests
//! open keeps its watcher till they end, together more than Linux lets a user
//! have (128 inotify instances), and one more would then watch nothing.

use std::{
    fs,
    path::Path,
    time::{Duration, Instant},
};

use library::{Library, saves};
use protocol::LibraryQuery;

#[test]
fn a_song_being_saved_causes_no_scan_till_it_lands() {
    let song = |name| {
        let album = "tests/fixtures/Artist A/First Album";
        fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).join(album).join(name)).unwrap()
    };
    let dir = std::env::temp_dir().join(format!("motif-watching-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    let music = dir.join("music");
    fs::create_dir_all(&music).unwrap();
    let opening = song("01 Opening.flac");
    fs::write(music.join("1.flac"), &opening).unwrap();
    let library = Library::open(&dir).unwrap();
    let path = music.to_string_lossy().into_owned();
    library.query(LibraryQuery::AddRoot { path }).unwrap();
    let until_shown = |tracks| {
        let begun = Instant::now();
        loop {
            let s = library.status();
            if s.tracks == tracks && !s.scanning && s.hashing == 0 {
                return;
            }
            assert!(
                begun.elapsed() < Duration::from_secs(20),
                "{tracks} never showed: {s:?}"
            );
            std::thread::sleep(Duration::from_millis(50));
        }
    };
    until_shown(1);
    let mut status = library.subscribe();
    status.borrow_and_update();
    // Written to for longer than the 3 s changes take to settle.
    let part = music.join(saves::part_name("stream:shelf:2"));
    let begun = Instant::now();
    while begun.elapsed() < Duration::from_secs(4) {
        fs::write(&part, &opening).unwrap();
        std::thread::sleep(Duration::from_millis(100));
    }
    assert!(
        !status.has_changed().unwrap(),
        "a scan, and nothing to find"
    );
    fs::rename(&part, music.join("2.flac")).unwrap();
    until_shown(2);
    let _ = fs::remove_dir_all(&dir);
}
