//! Lists that are kept beside chunks, such as the files a computer had at some time. They are
//! encrypted like everything else here, and a chunk stays for as long as one of them names it.

use std::collections::HashSet;

use uuid::Uuid;
use whiter_core::{CoreError, CoreResult};

use super::{LONG_PATIENCE, PointStore, SHORT_PATIENCE, is_damaged};
use crate::chunk::Digest;
use crate::folder::join;

/// What a list may be after it has been unpacked. A million files need about 150 MiB.
pub const MAX_LIST_BYTES: usize = 512 * 1024 * 1024;

fn list_path(dir: &str, name: &str) -> CoreResult<String> {
    let is_plain = |byte: u8| byte.is_ascii_alphanumeric() || byte == b'-';
    if name.is_empty() || name.len() > 64 || !name.bytes().all(is_plain) {
        return Err(CoreError::Validation(
            "the name of a list is not valid".to_owned(),
        ));
    }
    Ok(format!("{dir}/lists/{name}"))
}

fn purpose(owner: Uuid, name: &str) -> Vec<u8> {
    [b"list", &owner.as_bytes()[..], name.as_bytes()].concat()
}

impl PointStore {
    /// Keeps a list. The chunks it names, which are `digests`, must all be here.
    pub fn put_list(
        &self,
        source: &str,
        owner: Uuid,
        name: &str,
        content: &[u8],
        digests: impl Iterator<Item = Digest>,
    ) -> CoreResult<()> {
        let dir = self.dir(source, owner)?;
        let path = list_path(&dir, name)?;
        if content.len() > MAX_LIST_BYTES {
            return Err(CoreError::Validation("the list is too long".to_owned()));
        }
        let _turn = self.lock(&dir, LONG_PATIENCE)?;
        if let Some(digest) = self.without_chunk(&dir, digests, true)?.first() {
            return Err(CoreError::Conflict(format!("chunk {digest} is missing")));
        }
        self.folder.ensure_space()?;
        let encrypted = self.encrypt(&purpose(owner, name), content)?;
        self.folder.write(&path, &encrypted)
    }

    /// Names of the lists of an owner in alphabetical order.
    pub fn list_names(&self, source: &str, owner: Uuid) -> CoreResult<Vec<String>> {
        let dir = self.dir(source, owner)?;
        self.folder.names(&join(&dir, "lists"))
    }

    pub fn read_list(&self, source: &str, owner: Uuid, name: &str) -> CoreResult<Vec<u8>> {
        let dir = self.dir(source, owner)?;
        let path = list_path(&dir, name)?;
        let content = self
            .folder
            .read(&path)?
            .ok_or_else(|| CoreError::NotFound("there is no such list".to_owned()))?;
        self.decrypt(&purpose(owner, name), &content, MAX_LIST_BYTES)
            .ok_or_else(|| is_damaged(&path))
    }

    /// Removes lists, and then the chunks that none of the others names. `named` tells which
    /// chunks a list names.
    pub fn remove_lists(
        &self,
        source: &str,
        owner: Uuid,
        names: &[String],
        named: impl Fn(&[u8]) -> CoreResult<Vec<Digest>>,
    ) -> CoreResult<()> {
        let dir = self.dir(source, owner)?;
        let paths: CoreResult<Vec<String>> =
            names.iter().map(|name| list_path(&dir, name)).collect();
        let turn = self.lock(&dir, SHORT_PATIENCE)?;
        self.folder.remove(&paths?)?;
        let mut needed = HashSet::new();
        for name in self.folder.names(&join(&dir, "lists"))? {
            let content = self.read_list(source, owner, &name)?;
            let digests = named(&content)?;
            needed.extend(digests.iter().map(|digest| self.chunk_name(digest)));
        }
        let chunks = join(&dir, "chunks");
        let stored = self.folder.tree(&chunks)?;
        let is_needed = |path: &str| {
            let name = path.rsplit('/').next().unwrap_or_default();
            needed.contains(name)
        };
        let unused = stored.iter().filter(|file| !is_needed(&file.path));
        let unused: Vec<String> = unused.map(|file| join(&chunks, &file.path)).collect();
        self.remove_chunks(&dir, &unused, turn.as_ref())
    }

    /// Removes everything of an owner.
    pub fn remove_owner(&self, source: &str, owner: Uuid) -> CoreResult<()> {
        let dir = self.dir(source, owner)?;
        if self.folder.names(&dir)?.is_empty() {
            return Ok(());
        }
        let names = self.list_names(source, owner)?;
        self.remove_lists(source, owner, &names, |_| Ok(Vec::new()))?;
        super::lock(&self.known).remove(&dir);
        self.folder.remove_dir(&dir)
    }

    /// Bytes that the chunks of an owner take here.
    pub fn stored_bytes(&self, source: &str, owner: Uuid) -> CoreResult<u64> {
        let dir = self.dir(source, owner)?;
        let stored = self.folder.tree(&join(&dir, "chunks"))?;
        Ok(stored.iter().map(|file| file.bytes).sum())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    fn digests_of(list: &[u8]) -> CoreResult<Vec<Digest>> {
        let text = String::from_utf8_lossy(list);
        let digests = text.split_whitespace().map(str::parse::<Digest>);
        digests
            .collect::<Result<_, _>>()
            .map_err(|_| CoreError::Validation("not a list of digests".to_owned()))
    }

    #[test]
    fn chunks_stay_while_a_list_names_them() -> TestResult {
        let dir = tempfile::tempdir()?;
        let store = PointStore::open(dir.path().to_owned(), &[7; 32])?;
        let owner = Uuid::from_u128(1);
        let (first, second) = (b"first".to_vec(), b"second".to_vec());
        let (one, two) = (Digest::of(&first), Digest::of(&second));
        // A list cannot name what is not here.
        let both = format!("{one} {two}");
        let early = store.put_list("pc", owner, "a", both.as_bytes(), [one, two].into_iter());
        assert!(matches!(early, Err(CoreError::Conflict(_))));
        store.put_chunk("pc", owner, one, &first)?;
        store.put_chunk("pc", owner, two, &second)?;
        store.put_list("pc", owner, "a", both.as_bytes(), [one, two].into_iter())?;
        let only = one.to_string();
        store.put_list("pc", owner, "b", only.as_bytes(), [one].into_iter())?;
        assert_eq!(store.list_names("pc", owner)?, ["a", "b"]);
        assert_eq!(store.read_list("pc", owner, "a")?, both.as_bytes());
        assert!(
            store
                .put_list("pc", owner, "../a", b"", [].into_iter())
                .is_err()
        );
        assert!(store.stored_bytes("pc", owner)? > 0);

        store.remove_lists("pc", owner, &["a".to_owned()], digests_of)?;
        assert_eq!(store.chunk("pc", owner, one)?, first);
        assert!(store.chunk("pc", owner, two).is_err());
        assert!(matches!(
            store.read_list("pc", owner, "a"),
            Err(CoreError::NotFound(_))
        ));
        store.remove_owner("pc", owner)?;
        assert!(store.list_names("pc", owner)?.is_empty());
        assert!(store.chunk("pc", owner, one).is_err());
        store.remove_owner("pc", owner)?;
        Ok(())
    }
}
