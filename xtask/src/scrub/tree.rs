use super::{Rules, junk};
use std::{
    collections::BTreeSet,
    fs, io,
    path::Path,
    sync::atomic::{AtomicUsize, Ordering},
};

pub(super) fn scan(rules: &Rules, root: &Path, files: &[String]) -> io::Result<BTreeSet<String>> {
    let next = AtomicUsize::new(0);
    let worker = || {
        let mut hits = BTreeSet::new();
        while let Some(path) = files.get(next.fetch_add(1, Ordering::Relaxed)) {
            junk(path, &mut hits);
            let file = root.join(path);
            if file.is_file() && !file.is_symlink() {
                rules.blob(path, &fs::read(file)?, &mut hits, 0)?;
            }
        }
        Ok(hits)
    };
    let workers = std::thread::available_parallelism().map_or(1, |count| count.get().min(8));
    std::thread::scope(|scope| {
        let running: Vec<_> = (0..workers).map(|_| scope.spawn(worker)).collect();
        let mut hits = BTreeSet::new();
        for handle in running {
            let found: io::Result<BTreeSet<String>> = handle
                .join()
                .map_err(|_| io::Error::other("scrub worker stopped"))?;
            hits.extend(found?);
        }
        Ok(hits)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scrub::tests::rules;

    #[test]
    fn parallel_tree_scan_reports_every_file_and_fails_on_an_unreadable_one() -> io::Result<()> {
        let root = std::env::temp_dir().join(format!("airship-scrub-{}", std::process::id()));
        fs::create_dir_all(&root)?;
        let mut files: Vec<String> = (0..40).map(|index| format!("note-{index}.md")).collect();
        for file in &files {
            fs::write(root.join(file), "zorblax\n")?;
        }
        let hits = scan(&rules()?, &root, &files)?;
        files.push("broken.png".into());
        fs::write(root.join("broken.png"), b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR")?;
        let broken = scan(&rules()?, &root, &files);
        fs::remove_dir_all(&root)?;
        assert_eq!(hits.len(), 40);
        assert!(broken.is_err());
        Ok(())
    }
}
