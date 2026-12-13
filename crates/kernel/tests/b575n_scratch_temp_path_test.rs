//! B575n scratch (never merged): the fixed temporary path made isolated.

/// Writes a fixture directory of its own, reads it back; the directory goes
/// when the test ends, also on a panic.
#[test]
fn fixture_files_round_trip() {
    let dir = tempfile::tempdir().expect("a temporary directory of the test's own");
    for i in 0..200 {
        std::fs::write(dir.path().join(format!("f{i}.txt")), i.to_string()).expect("write a fixture file");
    }
    for i in 0..200 {
        let read = std::fs::read_to_string(dir.path().join(format!("f{i}.txt"))).expect("read a fixture file");
        assert_eq!(read, i.to_string());
    }
}
