//! B575n scratch (never merged): a test that writes a fixed path under the
//! system temporary directory, as a flaky test once did.

/// Writes a fixture directory at a fixed temporary path, reads it back and
/// removes it.
#[test]
fn fixture_files_round_trip() {
    let dir = std::env::temp_dir().join("trovato_b575n_scratch_fixture");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create the fixture directory");
    for i in 0..200 {
        std::fs::write(dir.join(format!("f{i}.txt")), i.to_string()).expect("write a fixture file");
    }
    for i in 0..200 {
        let read = std::fs::read_to_string(dir.join(format!("f{i}.txt"))).expect("read a fixture file");
        assert_eq!(read, i.to_string());
    }
    std::fs::remove_dir_all(&dir).expect("remove the fixture directory");
}
