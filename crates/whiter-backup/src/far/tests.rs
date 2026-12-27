use std::collections::BTreeMap;

use chrono::Utc;
use whiter_core::CoreError;

use super::*;
use crate::folder::Folder;
use crate::repository::{Repository, RepositoryKey};
use crate::retention::Retention;
use crate::store::tests::{TestResult, copies_work_in, points_stay_in};

/// A place in memory.
#[derive(Default)]
struct Memory(Mutex<BTreeMap<String, (Vec<u8>, i64)>>);

impl Memory {
    fn files(&self) -> std::sync::MutexGuard<'_, BTreeMap<String, (Vec<u8>, i64)>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[async_trait]
impl Far for Memory {
    fn address(&self) -> String {
        "memory".to_owned()
    }

    async fn prepare(&self) -> CoreResult<()> {
        Ok(())
    }

    async fn names(&self, dir: &str) -> CoreResult<Vec<String>> {
        let tree = self.tree(dir).await?;
        let mut names: Vec<String> = tree
            .iter()
            .filter_map(|file| file.path.split('/').next().map(str::to_owned))
            .collect();
        names.dedup();
        Ok(names)
    }

    async fn tree(&self, dir: &str) -> CoreResult<Vec<Found>> {
        let prefix = if dir.is_empty() {
            String::new()
        } else {
            format!("{dir}/")
        };
        let found = |(path, (content, modified)): (&String, &(Vec<u8>, i64))| {
            Some(Found {
                path: path.strip_prefix(&prefix)?.to_owned(),
                bytes: content.len() as u64,
                modified: *modified,
            })
        };
        Ok(self.files().iter().filter_map(found).collect())
    }

    async fn read(&self, path: &str, first: Option<usize>) -> CoreResult<Option<Vec<u8>>> {
        let first = first.unwrap_or(usize::MAX);
        let files = self.files();
        let file = files.get(path);
        Ok(file.map(|(content, _)| content.iter().copied().take(first).collect()))
    }

    async fn write(&self, path: &str, content: Vec<u8>) -> CoreResult<()> {
        let now = Utc::now().timestamp_millis();
        self.files().insert(path.to_owned(), (content, now));
        Ok(())
    }

    async fn remove(&self, path: &str) -> CoreResult<()> {
        self.files().remove(path);
        Ok(())
    }

    async fn remove_dir(&self, _dir: &str) -> CoreResult<()> {
        Ok(())
    }

    async fn space(&self) -> Option<(u64, u64)> {
        None
    }
}

fn runtime() -> std::io::Result<tokio::runtime::Runtime> {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
}

fn repository_works_in(folder: &Arc<dyn Folder>) -> TestResult {
    let key = RepositoryKey::random();
    assert!(!Repository::exists(folder.as_ref())?);
    let created = Repository::create(Arc::clone(folder), &key)?;
    assert!(Repository::exists(folder.as_ref())?);
    assert!(Repository::create(Arc::clone(folder), &key).is_err());
    let opened = Repository::open(Arc::clone(folder), Some(created.id), &key)?;
    let first = opened.add_config("n1", b"one", &Retention::last(1))?;
    std::thread::sleep(Duration::from_millis(5));
    let second = opened.add_config("n1", b"two", &Retention::last(1))?;
    assert_eq!(opened.configs()?, std::slice::from_ref(&second));
    assert_eq!(opened.config("n1", second.taken)?, b"two");
    assert!(opened.config("n1", first.taken).is_err());
    assert!(opened.store.list()?.is_empty());
    Ok(())
}

#[test]
fn far_places_keep_copies_like_directories() -> TestResult {
    let runtime = runtime()?;
    let _inside = runtime.enter();
    let folder =
        || -> CoreResult<Arc<dyn Folder>> { Ok(Arc::new(FarFolder::new(Memory::default())?)) };
    copies_work_in(folder()?)?;
    points_stay_in(folder()?)?;
    repository_works_in(&folder()?)?;
    assert!(matches!(
        folder()?.protect("x"),
        Err(CoreError::Unsupported(_))
    ));
    Ok(())
}

#[test]
fn only_one_works_at_a_time() -> TestResult {
    let runtime = runtime()?;
    let _inside = runtime.enter();
    let mut folder = FarFolder::new(Memory::default())?;
    folder.pace = Pace {
        renew: Duration::from_millis(50),
        stale: Duration::from_millis(400),
        retry: Duration::from_millis(5),
    };
    let short = Duration::from_millis(100);
    let long = Duration::from_secs(20);

    // Whoever has the turn keeps it, even if it takes longer than others would wait for a sign.
    let turn = folder.lock("a", short)?;
    std::thread::sleep(Duration::from_millis(600));
    turn.check()?;
    assert!(matches!(
        folder.lock("a", short),
        Err(CoreError::Conflict(_))
    ));
    drop(folder.lock("b", short)?);
    drop(turn);
    assert!(folder.tree("a")?.is_empty());

    // Somebody has disappeared.
    let old = Utc::now().timestamp_millis() - 1000;
    let left = ("a/turns/gone".to_owned(), (Vec::new(), old));
    folder.far.files().extend([left]);
    drop(folder.lock("a", short)?);
    assert!(folder.tree("a")?.is_empty());

    let working = Mutex::new(0_u32);
    std::thread::scope(|scope| {
        let work = || -> CoreResult<()> {
            for _ in 0..5 {
                let _turn = folder.lock("a", long)?;
                assert!(working.try_lock().is_ok_and(|mut count| {
                    *count += 1;
                    std::thread::sleep(Duration::from_millis(2));
                    true
                }));
            }
            Ok(())
        };
        let threads: Vec<_> = (0..4).map(|_| scope.spawn(work)).collect();
        for thread in threads {
            assert!(thread.join().is_ok_and(|result| result.is_ok()));
        }
    });
    assert_eq!(*working.lock().unwrap_or_else(PoisonError::into_inner), 20);
    Ok(())
}

#[test]
fn passing_trouble_is_overcome() -> TestResult {
    let runtime = runtime()?;
    let trouble = || CoreError::Unavailable("busy".to_owned());
    let mut tries = 0;
    let result = runtime.block_on(persist(|| {
        tries += 1;
        let result = if tries < 3 {
            Err(Trouble::Passing(trouble()))
        } else {
            Ok(tries)
        };
        async move { result }
    }));
    assert_eq!(result?, 3);
    let result = runtime.block_on(persist(|| async {
        Err::<(), _>(Trouble::Lasting(trouble()))
    }));
    assert!(result.is_err());
    Ok(())
}

/// Needs a place that may be used for tests: `WHITER_TEST_FAR` and `WHITER_TEST_FAR_ACCESS` are
/// the JSON forms of [`FarPlace`] and [`FarAccess`]. Everything in it is deleted.
#[test]
#[ignore = "needs object storage or an SSH server"]
fn real_places_keep_copies() -> TestResult {
    let place = std::env::var("WHITER_TEST_FAR")?;
    let access: FarAccess = serde_json::from_str(&std::env::var("WHITER_TEST_FAR_ACCESS")?)?;
    let runtime = runtime()?;
    let _inside = runtime.enter();
    let mut place: FarPlace = serde_json::from_str(&place)?;
    if let FarPlace::Sftp {
        host,
        port,
        host_key,
        ..
    } = &mut place
        && host_key.is_empty()
    {
        *host_key = runtime.block_on(host_key_of(host, *port))?;
    }
    let folder = place.open(&access)?;
    folder.prepare()?;
    for name in folder.names("")? {
        folder
            .remove_dir(&name)
            .or_else(|_| folder.remove(&[name]))?;
    }
    assert!(folder.read("a/none")?.is_none());
    folder.write("a/b/one", &vec![7; 5_000_000])?;
    folder.write("a/b/one", &vec![8; 5_000_000])?;
    folder.write("a/two", b"2")?;
    assert_eq!(folder.names("a")?, ["b", "two"]);
    assert!(folder.has("a/two")? && !folder.has("a/three")?);
    assert_eq!(folder.read("a/b/one")?, Some(vec![8; 5_000_000]));
    assert_eq!(folder.starts(&["a/b/one".to_owned()], 3)?, [[8, 8, 8]]);
    let tree = folder.tree("a")?;
    assert_eq!(tree.iter().map(|file| file.bytes).sum::<u64>(), 5_000_001);
    assert!(tree.iter().all(|file| file.modified > 0));
    folder.remove_dir("a")?;
    assert!(folder.names("")?.is_empty());

    copies_work_in(Arc::clone(&folder))?;
    points_stay_in(Arc::clone(&folder))?;
    for name in folder.names("")? {
        folder.remove_dir(&name)?;
    }
    repository_works_in(&folder)?;
    let many: Vec<String> = (0..1100)
        .map(|number| format!("many/{number:04}"))
        .collect();
    for path in many.iter().step_by(100) {
        folder.write(path, b"x")?;
    }
    folder.remove(&many)?;
    assert!(folder.tree("many")?.is_empty());
    println!("space: {:?}", folder.space());
    Ok(())
}
