//! Fail only the selected writer, never other tests or recovery handles.
//! The backend forwards real file I/O, including the v2 header offset.
use super::*;
use redb::{BackendError, StorageBackend};

#[derive(Debug, Clone, Copy)]
enum Failure {
    Once,
    Persistent,
    After,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Op {
    Write,
    Resize,
    Sync,
}

#[derive(Debug)]
struct Trial {
    mode: Failure,
    at: usize,
    events: Vec<Op>,
}

type Control = Arc<Mutex<Option<Trial>>>;

#[derive(Debug)]
struct Backend<B>(B, Control);

type Io<T> = std::result::Result<T, BackendError>;

impl<B> Backend<B> {
    fn change(&self, op: Op, forward: impl FnOnce() -> Io<()>) -> Io<()> {
        let fail = {
            let mut guard = self.1.lock().unwrap();
            guard.as_mut().and_then(|trial| {
                trial.events.push(op);
                let n = trial.events.len();
                (n == trial.at || (n > trial.at && matches!(trial.mode, Failure::Persistent)))
                    .then_some(trial.mode)
            })
        };
        match fail {
            None => forward(),
            Some(mode) => {
                if matches!(mode, Failure::After) {
                    forward()?;
                }
                Err(std::io::Error::other("point batch I/O failure").into())
            }
        }
    }
}

impl<B: StorageBackend> StorageBackend for Backend<B> {
    fn len(&self) -> Io<u64> {
        self.0.len()
    }

    fn read(&self, offset: u64, out: &mut [u8]) -> Io<()> {
        self.0.read(offset, out)
    }

    fn write(&self, offset: u64, data: &[u8]) -> Io<()> {
        self.change(Op::Write, || self.0.write(offset, data))
    }

    fn set_len(&self, len: u64) -> Io<()> {
        self.change(Op::Resize, || self.0.set_len(len))
    }

    fn sync_data(&self) -> Io<()> {
        self.change(Op::Sync, || self.0.sync_data())
    }
}

fn open(path: &Path, control: &Control, budget: &Budget) -> Result<PointWriter> {
    let db = Database::builder()
        .set_cache_size(16 * 1024 * 1024)
        .set_check_integrity_on_open(true)
        .create_with_backend(Backend(disk::test_payload(path)?, Arc::clone(control)))
        .map_err(storage)?;
    let options = StoreOptions::default();
    let version = Version::initial(&db.begin_read().map_err(storage)?, options, Some(budget))?;
    version.reader.verify_indexes(budget)?;
    Ok(PointWriter {
        current: RwLock::new(Some(Arc::new(version))),
        writer: Mutex::new(()),
        options,
        db,
    })
}

fn scores(reader: &RecordReader) -> Result<[i64; 2]> {
    assert_eq!(score(reader, "b")?, 20);
    Ok([score(reader, "根")?, score(reader, "tail")?])
}

fn update(writer: &PointWriter, a: i64, b: i64) -> Result<()> {
    let changes = [(json!("根"), a), (json!("tail"), b)];
    let stats = writer.set_i64_batch("V", "score", &changes, &Budget::default())?;
    assert_eq!(stats.changed_records, 2);
    Ok(())
}

#[derive(Debug, Clone, Copy)]
enum Phase {
    Commit,
    Close,
}

// A resize and sync may occur while staging. Calibrate that prefix on a
// separate copy before testing the public batch API, without committing it.
fn staged_io(seed: &Path) -> Result<Vec<Op>> {
    let f = Fixture::new();
    fs::copy(seed, &f.0).map_err(storage)?;
    let control = Control::default();
    let budget = Budget::default();
    let writer = open(&f.0, &control, &budget)?;
    let _pin = writer.snapshot()?;
    let changes = [(json!("根"), 11), (json!("tail"), 21)];
    *control.lock().unwrap() = Some(Trial {
        mode: Failure::Once,
        at: usize::MAX,
        events: vec![],
    });
    let (tx, _) = writer
        .stage("V", "score", changes.iter().map(|(k, v)| (k, *v)), &budget)?
        .unwrap();
    let events = control.lock().unwrap().take().unwrap().events;
    tx.abort().map_err(storage)?;
    Ok(events)
}

fn exercise(
    seed: &Path,
    phase: Phase,
    mode: Failure,
    at: usize,
    pre_commit: bool,
) -> Result<Vec<Op>> {
    let f = Fixture::new();
    fs::copy(seed, &f.0).map_err(storage)?;
    let budget = Budget::default();
    let control = Control::default();
    let writer = open(&f.0, &control, &budget)?;
    let pinned = writer.snapshot()?;
    assert_eq!(scores(&pinned)?, [10, 20]);
    let arm = || {
        *control.lock().unwrap() = Some(Trial {
            mode,
            at,
            events: vec![],
        });
    };
    let finish = || control.lock().unwrap().take().unwrap().events;
    let (result, events) = match phase {
        Phase::Commit => {
            arm();
            let result = update(&writer, 11, 21);
            let events = finish();
            if let Err(e) = &result {
                assert_eq!(
                    e.message.contains("commit outcome uncertain"),
                    !pre_commit,
                    "{e}"
                );
                if !pre_commit {
                    assert!(writer.snapshot().is_err());
                    assert!(
                        writer
                            .set_i64("V", &json!("tail"), "score", 22, &budget)
                            .is_err()
                    );
                } else {
                    assert!(Arc::ptr_eq(&writer.snapshot()?.version, &pinned.version));
                }
            }
            drop(pinned);
            if result.is_ok() {
                writer.close()?;
            } else {
                drop(writer);
            }
            (result, events)
        }
        Phase::Close => {
            update(&writer, 11, 21)?;
            assert_eq!(scores(&pinned)?, [10, 20]);
            assert_eq!(scores(&*writer.snapshot()?)?, [11, 21]);
            drop(pinned);
            arm();
            (writer.close(), finish())
        }
    };
    let hit = events.get(at - 1);
    if hit.is_some() {
        assert_eq!(result.unwrap_err().stage, "storage");
    } else {
        result?;
        // A writable reopen could repair a failed close and hide the problem.
        let reader = RecordReader::open(&f.0)?;
        assert_eq!(scores(&reader)?, [11, 21]);
        reader.verify_indexes(&budget)?;
    }

    let recovered = PointWriter::open(&f.0, &budget)?;
    let values = scores(&*recovered.snapshot()?)?;
    if hit.is_none() || matches!(phase, Phase::Close) {
        assert_eq!(values, [11, 21]);
    } else if pre_commit || (at == 1 && !matches!(mode, Failure::After)) {
        assert_eq!(values, [10, 20]);
    } else {
        assert!(matches!(values, [10, 20] | [11, 21]), "{values:?}");
    }
    if let Some(op) = hit {
        eprintln!("{phase:?} {mode:?} #{at}: {op:?} precommit={pre_commit} recovered {values:?}");
    } else {
        eprintln!("{phase:?} control: {events:?}");
    }
    update(&recovered, 12, 22)?;
    recovered.close()?;
    reopen(&f.0, 20)?;
    assert_eq!(scores(&RecordReader::open(&f.0)?)?, [12, 22]);
    Ok(events)
}

fn sweep(phase: Phase) -> Result<()> {
    let original = Fixture::new();
    seed(&original.0, false)?;
    let mut tx = Store::open_existing(&original.0)?.begin()?;
    // Space the two changed rows apart, with a separate control key in between.
    tx.graph()
        .update(2, "label", json!("p".repeat(16 * 1024)))?;
    tx.graph().insert_node_id(
        "V",
        Props::from_iter([
            ("id".into(), json!("tail")),
            ("score".into(), json!(20)),
            ("label".into(), json!("Y")),
            ("ready".into(), json!(true)),
        ]),
    )?;
    tx.commit()?;
    indexes(&original, "label")?;
    // Capture the actual success path instead of assuming a fixed I/O count.
    let expected = exercise(&original.0, phase, Failure::Once, usize::MAX, false)?;
    let prefix = match phase {
        Phase::Commit => {
            let prefix = staged_io(&original.0)?;
            assert!(!prefix.is_empty(), "fixture did not exercise staging I/O");
            prefix
        }
        Phase::Close => Vec::new(),
    };
    assert!(expected.starts_with(&prefix));
    let after_staging = &expected[prefix.len()..];
    assert!(after_staging.contains(&Op::Write) && after_staging.contains(&Op::Sync));
    for mode in [Failure::Once, Failure::Persistent, Failure::After] {
        for at in 1..=expected.len() {
            let events = exercise(&original.0, phase, mode, at, at <= prefix.len())?;
            assert!(
                events.starts_with(&expected[..at]),
                "{phase:?} {mode:?} #{at} {events:?}"
            );
        }
    }
    Ok(())
}

#[test]
fn a_write_or_sync_failure_cannot_publish_a_partial_batch() -> Result<()> {
    sweep(Phase::Commit)
}

#[test]
fn a_close_failure_cannot_undo_an_acknowledged_batch() -> Result<()> {
    sweep(Phase::Close)
}
