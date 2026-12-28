//! The same behavior in every kind of pool, checked with real storage.
//!
//! `WHITER_TEST_POOLS` lists locations as accepted by `PoolSpec`, separated by commas. Without it
//! only a temporary directory is tested. Needs `qemu-img` and, except for directories, root.
#![cfg(target_os = "linux")]

use std::path::{Path, PathBuf};
use std::sync::Arc;

use whiter_core::{
    BoxedStream, ByteRange, CoreError, CoreResult, ImageFormat, ImportedImage, MigrationLink,
    Progress, SharedLink,
};
use whiter_storage::process::run;
use whiter_storage::{
    CopySource, KEY_SECRET, Pool, PoolSpec, Receiver, Relay, Volume, VolumeAccess, VolumeState,
    image, image_options,
};

type TestError = Box<dyn std::error::Error>;
type TestResult = Result<(), TestError>;

const KEY: &str = "0123456789abcdef0123456789abcdef";

fn qemu_img() -> PathBuf {
    std::env::var_os("WHITER_TEST_BIN_DIR").map_or_else(
        || PathBuf::from("qemu-img"),
        |dir| Path::new(&dir).join("qemu-img"),
    )
}

fn qemu_io() -> PathBuf {
    qemu_img().with_file_name("qemu-io")
}

/// Runs a `qemu-io` command such as `write -P 7 0 1M` on a volume.
async fn io(volume: &Volume, key: Option<&str>, command: &str) -> TestResult {
    io_within(volume, 1, key, command).await
}

async fn io_within(volume: &Volume, size_gib: u32, key: Option<&str>, command: &str) -> TestResult {
    let node = image_options(&volume.blockdev("test", size_gib, key.is_some())?);
    let secret = format!("secret,id={KEY_SECRET},file=/dev/stdin");
    let mut args = vec!["--image-opts", "-c", command];
    if key.is_some() {
        args.extend(["--object", &secret]);
    }
    args.push(&node);
    let output = run(&qemu_io(), &args, key).await?;
    // It reports a wrong pattern, but not through its exit status.
    if output.contains("failed") {
        return Err(format!("{command}: {output}").into());
    }
    Ok(())
}

async fn exercise(location: &str) -> TestResult {
    let pool = Pool::open("test", &location.parse::<PoolSpec>()?, &qemu_img()).await?;
    let names = ["900-t-disk0", "901-t-disk0", "902-t-disk0", "903-t-disk0"];
    let [base, linked, copy, encrypted] = names;
    for name in [linked, copy, encrypted, base] {
        pool.delete(name).await?;
    }

    // An unfinished volume is recognizable, and its name is taken.
    pool.create_target(copy, 1, None).await?;
    assert_eq!(pool.state(copy).await?, VolumeState::Incomplete);
    assert!(matches!(
        pool.create(copy, 1, None, None).await,
        Err(CoreError::Conflict(_))
    ));
    pool.delete(copy).await?;
    pool.delete(copy).await?;
    assert_eq!(pool.state(copy).await?, VolumeState::Missing);

    pool.create(base, 1, None, None).await?;
    assert_eq!(pool.state(base).await?, VolumeState::Complete);
    io(&pool.volume(base), None, "read -P 0 0 8M").await?;
    io(&pool.volume(base), None, "write -P 7 1M 1M").await?;
    // The last sector exists and the one behind it does not.
    io(&pool.volume(base), None, "write -P 9 1073741312 512").await?;
    assert!(
        io(&pool.volume(base), None, "write -P 9 1G 512")
            .await
            .is_err()
    );

    // Clones start with the content of the sealed volume and do not change it.
    pool.seal(base).await?;
    pool.seal(base).await?;
    pool.create_linked(base, linked).await?;
    assert_eq!(pool.state(linked).await?, VolumeState::Complete);
    io(&pool.volume(linked), None, "read -P 7 1M 1M").await?;
    io(&pool.volume(linked), None, "write -P 8 1M 1M").await?;
    let source = pool.volume(base).blockdev("source", 1, false)?;
    pool.create(copy, 1, Some(&source), None).await?;
    io(&pool.volume(copy), None, "read -P 7 1M 1M").await?;
    io(&pool.volume(copy), None, "read -P 9 1073741312 512").await?;
    io(&pool.volume(linked), None, "read -P 8 1M 1M").await?;

    // Encryption adds nothing the guest could see and hides the content without the key.
    pool.create(encrypted, 1, Some(&source), Some(KEY)).await?;
    let volume = pool.volume(encrypted);
    io(&volume, Some(KEY), "read -P 7 1M 1M").await?;
    io(&volume, Some(KEY), "read -P 0 2M 8M").await?;
    io(&volume, Some(KEY), "read -P 9 1073741312 512").await?;
    assert!(io(&volume, Some("wrong"), "read 0 512").await.is_err());

    for (name, key) in [(linked, None), (encrypted, Some(KEY))] {
        snapshots(&pool, name, key).await?;
    }

    for key in [None, Some(KEY)] {
        growth(&pool, key).await?;
    }

    transfer(pool, &[(base, None), (encrypted, Some(KEY))]).await?;
    let pool = Pool::open("test", &location.parse::<PoolSpec>()?, &qemu_img()).await?;

    // A source that does not fit is refused and leaves nothing behind.
    let larger = "904-t-disk0";
    pool.delete(larger).await?;
    pool.create(larger, 2, None, None).await?;
    let source = pool.volume(larger).blockdev("source", 2, false)?;
    pool.delete(copy).await?;
    let refused = pool.create(copy, 1, Some(&source), None).await;
    assert!(
        matches!(refused, Err(CoreError::Validation(_))),
        "{refused:?}"
    );
    assert_eq!(pool.state(copy).await?, VolumeState::Missing);
    pool.delete(larger).await?;

    pool.set_complete(linked, false).await?;
    assert_eq!(pool.state(linked).await?, VolumeState::Incomplete);
    assert_eq!(pool.list("90").await?.len(), 3);
    assert_eq!(pool.list("901-").await?, [linked]);
    let status = pool.status().await;
    assert!(
        status.online && status.available_bytes > 0 && status.available_bytes <= status.total_bytes
    );
    for name in [linked, encrypted, base] {
        pool.delete(name).await?;
    }
    assert!(pool.list("90").await?.is_empty());
    Ok(())
}

/// `name` is a volume with 1 MiB of content at 1 MiB, 7 or 8 depending on where it comes from.
async fn snapshots(pool: &Pool, name: &str, key: Option<&str>) -> TestResult {
    let volume = pool.volume(name);
    let access = VolumeAccess {
        name,
        size_gib: 1,
        key,
    };
    assert!(pool.snapshots(access).await?.is_empty());
    io(&volume, key, "write -P 1 1M 1M").await?;
    pool.take_snapshot(access, "one").await?;
    io(&volume, key, "write -P 2 1M 1M").await?;
    pool.take_snapshot(access, "two").await?;
    io(&volume, key, "write -P 3 1M 2M").await?;
    assert_eq!(pool.snapshots(access).await?, ["one", "two"]);
    assert!(pool.take_snapshot(access, "one").await.is_err());
    assert!(matches!(
        pool.check_restore(access, "three").await,
        Err(CoreError::NotFound(_))
    ));

    // As often as needed, because the snapshot stays.
    for _ in 0..2 {
        pool.check_restore(access, "two").await?;
        pool.restore_snapshot(access, "two").await?;
        assert_eq!(pool.state(name).await?, VolumeState::Complete);
        io(&volume, key, "read -P 2 1M 1M").await?;
        io(&volume, key, "read -P 0 2M 1M").await?;
        io(&volume, key, "write -P 4 1M 2M").await?;
    }
    if let Err(err) = pool.check_restore(access, "one").await {
        // Only ZFS insists on this.
        assert!(err.to_string().contains("delete two first"), "{err}");
        pool.delete_snapshot(access, "two").await?;
        pool.check_restore(access, "one").await?;
    }
    pool.restore_snapshot(access, "one").await?;
    io(&volume, key, "read -P 1 1M 1M").await?;
    pool.delete_snapshot(access, "two").await?;
    pool.delete_snapshot(access, "two").await?;
    assert_eq!(pool.snapshots(access).await?, ["one"]);
    io(&volume, key, "read -P 1 1M 1M").await?;
    if key.is_some() {
        pool.delete_snapshot(access, "one").await?;
        // What the caller expects to find.
        io(&volume, key, "write -P 7 1M 1M").await?;
    }
    // Otherwise it goes together with its volume.
    Ok(())
}

/// Volumes grow without losing anything, and what was taken from them before stays usable.
async fn growth(pool: &Pool, key: Option<&str>) -> TestResult {
    let (name, copy) = ("906-t-disk0", "907-t-disk0");
    pool.delete(copy).await?;
    pool.delete(name).await?;
    pool.create(name, 1, None, key).await?;
    let volume = pool.volume(name);
    let access = |size_gib| VolumeAccess {
        name,
        size_gib,
        key,
    };
    io(&volume, key, "write -P 5 1M 1M").await?;
    io(&volume, key, "write -P 6 1073741312 512").await?;
    pool.take_snapshot(access(1), "small").await?;
    io(&volume, key, "write -P 7 1M 1M").await?;

    // Repeating it changes nothing, and nothing ever becomes smaller.
    for size_gib in [2, 2, 1] {
        pool.grow(access(size_gib)).await?;
    }
    io_within(&volume, 2, key, "read -P 7 1M 1M").await?;
    io_within(&volume, 2, key, "read -P 6 1073741312 512").await?;
    io_within(&volume, 2, key, "write -P 8 2147483136 512").await?;
    io_within(&volume, 2, key, "read -P 8 2147483136 512").await?;
    pool.take_snapshot(access(2), "large").await?;

    if key.is_none() {
        // Filling an encrypted volume takes long, so only one of them is.
        for (snapshot, expected, size_gib, key) in
            [("small", 5, 2, Some(KEY)), ("large", 7, 3, None)]
        {
            let source = CopySource {
                pool,
                name,
                snapshot: Some(snapshot),
            };
            pool.create_copy(copy, size_gib, source, key).await?;
            let copied = pool.volume(copy);
            let read = format!("read -P {expected} 1M 1M");
            io_within(&copied, size_gib, key, &read).await?;
            io_within(&copied, size_gib, key, "read -P 6 1073741312 512").await?;
            let last = (u64::from(size_gib) << 30) - 512;
            io_within(&copied, size_gib, key, &format!("read {last} 512")).await?;
            pool.delete(copy).await?;
        }
        let source = CopySource {
            pool,
            name,
            snapshot: None,
        };
        pool.create_copy(copy, 2, source, None).await?;
        io_within(&pool.volume(copy), 2, None, "read -P 8 2147483136 512").await?;
        pool.delete(copy).await?;
        // Nothing of the views is left.
        assert_eq!(pool.list("907-").await?.len(), 0);
    }

    // An older snapshot brings its content back, but not its size.
    pool.delete_snapshot(access(2), "large").await?;
    pool.check_restore(access(2), "small").await?;
    pool.restore_snapshot(access(2), "small").await?;
    io_within(&volume, 2, key, "read -P 5 1M 1M").await?;
    io_within(&volume, 2, key, "write -P 9 2147483136 512").await?;
    pool.delete(name).await?;
    Ok(())
}

/// Leads directly to the receiving end, as if it were on another host.
struct ToReceiver {
    pool: Pool,
    receiver: Receiver,
    volume: String,
    key: Option<&'static str>,
}

#[async_trait::async_trait]
impl MigrationLink for ToReceiver {
    async fn connect(&self, _channel: &str) -> CoreResult<BoxedStream> {
        let nbd = qemu_img().with_file_name("qemu-nbd");
        let stream = self
            .receiver
            .open(&nbd, &self.pool, &self.volume, 1, self.key)
            .await?;
        Ok(Box::pin(stream))
    }
}

/// Sends volumes through the same steps as between two hosts.
async fn transfer(mut pool: Pool, volumes: &[(&str, Option<&'static str>)]) -> TestResult {
    let dir = tempfile::tempdir()?;
    let target = "905-t-disk0";
    for (source, key) in volumes {
        pool.delete(target).await?;
        pool.create_target(target, 1, *key).await?;
        let link = Arc::new(ToReceiver {
            pool,
            receiver: Receiver::new(dir.path(), "disk0"),
            volume: target.to_owned(),
            key: *key,
        });
        let progress = Arc::new(Progress::default());
        let shared: SharedLink = link.clone();
        let relay = Relay::start(dir.path().join("out"), shared, "disk0", progress.clone())?;
        link.pool.send(source, 1, *key, &relay).await?;
        drop(relay);
        link.receiver.finish().await?;
        link.pool.set_complete(target, true).await?;
        assert!(progress.done() > 1 << 20);
        assert!(!dir.path().join("disk0.nbd").exists());

        let volume = link.pool.volume(target);
        io(&volume, *key, "read -P 7 1M 1M").await?;
        io(&volume, *key, "read -P 0 2M 8M").await?;
        io(&volume, *key, "read -P 9 1073741312 512").await?;

        // Only volumes that wait for content can be written to.
        assert!(link.connect("disk0").await.is_err());
        let mut link = link;
        pool = loop {
            // The relay lets go of its connections in the background.
            match Arc::try_unwrap(link) {
                Ok(link) => break link.pool,
                Err(shared) => link = shared,
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        };
        pool.delete(target).await?;
    }
    Ok(())
}

/// Images as written by QEMU, whose sizes and content must be read correctly from every format.
async fn import_formats(dir: &Path) -> TestResult {
    let import = dir.join("import");
    std::fs::create_dir(&import)?;
    let raw = import.join("source.raw");
    std::fs::write(&raw, [])?;
    std::fs::File::options()
        .write(true)
        .open(&raw)?
        .set_len(300 << 20)?;
    let raw_text = raw.to_str().ok_or("path")?;
    run(
        &qemu_io(),
        &["-f", "raw", "-c", "write -P 5 7M 1M", raw_text],
        None,
    )
    .await?;
    let pool = Pool::open("test", &PoolSpec::Directory(dir.join("pool")), &qemu_img()).await?;
    let formats = [
        ("raw", "a.img", "", ImageFormat::Raw),
        ("qcow2", "b.img", "", ImageFormat::Qcow2),
        (
            "vmdk",
            "c.vmdk",
            "subformat=monolithicSparse",
            ImageFormat::Vmdk,
        ),
        (
            "vmdk",
            "d.vmdk",
            "subformat=monolithicFlat",
            ImageFormat::Vmdk,
        ),
        (
            "vmdk",
            "e.vmdk",
            "subformat=streamOptimized",
            ImageFormat::Vmdk,
        ),
        (
            "vmdk",
            "f.vmdk",
            "subformat=twoGbMaxExtentSparse",
            ImageFormat::Vmdk,
        ),
        ("vhdx", "g.vhdx", "", ImageFormat::Vhdx),
        (
            "vpc",
            "h.vhd",
            "subformat=dynamic,force_size=on",
            ImageFormat::Vhd,
        ),
        (
            "vpc",
            "i.vhd",
            "subformat=fixed,force_size=on",
            ImageFormat::Vhd,
        ),
        ("vdi", "j.vdi", "", ImageFormat::Vdi),
    ];
    for (driver, file, options, format) in formats {
        let path = import.join(file);
        let path_text = path.to_str().ok_or("path")?;
        let mut args = vec!["convert", "-f", "raw", "-O", driver];
        if !options.is_empty() {
            args.extend(["-o", options]);
        }
        args.extend([raw_text, path_text]);
        run(&qemu_img(), &args, None).await?;

        let info = image::inspect(&path, None).map_err(|err| format!("{file}: {err}"))?;
        assert_eq!(info.format, format, "{file}");
        assert_eq!(info.virtual_bytes, 300 << 20, "{file}");
        let mut imported = ImportedImage {
            file: file.to_owned(),
            format,
            range: None,
        };
        // The same image as a member of an archive, which only works for single files.
        if !["d.vmdk", "f.vmdk"].contains(&file) {
            let content = std::fs::read(&path)?;
            let archive = [&[1u8; 512][..], &content, &[2u8; 1024]].concat();
            imported.file = format!("{file}.ova");
            std::fs::write(import.join(&imported.file), archive)?;
            imported.range = Some(ByteRange {
                offset: 512,
                length: content.len() as u64,
            });
        }
        let node = image::node(&import, &imported)?;
        pool.create("disk", 1, Some(&node), None)
            .await
            .map_err(|err| format!("{file}: {err}"))?;
        for command in ["read -P 0 0 7M", "read -P 5 7M 1M", "read -P 0 8M 1016M"] {
            io(&pool.volume("disk"), None, command)
                .await
                .map_err(|err| format!("{file}: {err}"))?;
        }
        pool.delete("disk").await?;
    }
    Ok(())
}

fn has_qemu_img() -> std::io::Result<bool> {
    let available = run_blocking(run(&qemu_img(), &["--version"], None))?.is_ok();
    if !available {
        eprintln!("skipped: qemu-img is not installed");
    }
    Ok(available)
}

#[test]
fn images_of_other_hypervisors_are_understood() -> TestResult {
    if !has_qemu_img()? {
        return Ok(());
    }
    let dir = tempfile::tempdir()?;
    run_blocking(import_formats(dir.path()))?
}

#[test]
fn every_pool_behaves_the_same() -> TestResult {
    let dir = tempfile::tempdir()?;
    let mut locations = vec![dir.path().join("a,b").to_string_lossy().into_owned()];
    if let Ok(configured) = std::env::var("WHITER_TEST_POOLS") {
        locations.extend(configured.split(',').map(str::to_owned));
    } else if !has_qemu_img()? {
        return Ok(());
    }
    std::thread::scope(|scope| {
        let mut threads = Vec::new();
        for location in &locations {
            let test = move || match run_blocking(exercise(location)) {
                Ok(Ok(())) => Ok(()),
                Ok(Err(err)) => Err(format!("{location}: {err}")),
                Err(err) => Err(format!("{location}: {err}")),
            };
            threads.push(scope.spawn(test));
        }
        for thread in threads {
            thread.join().map_err(|_| "a test panicked")??;
        }
        Ok(())
    })
}

fn run_blocking<T>(future: impl Future<Output = T>) -> std::io::Result<T> {
    Ok(tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(future))
}
