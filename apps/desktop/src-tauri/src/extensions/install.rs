use super::{manifest, ExtensionError};
use cap_fs_ext::{DirExt, FollowSymlinks, OpenOptionsFollowExt};
use cap_std::{
    ambient_authority,
    fs::{Dir, Metadata, OpenOptions},
};
use std::{
    io::{self, Read, Write},
    path::{Component, Path},
};

const MANIFEST: &str = "turing-extension.json";
const MAX_ENTRIES: usize = 200;
const MAX_BYTES: u64 = 5 * 1024 * 1024;

pub(super) fn clear_orphan(
    root: &Path,
    id: &str,
    version: &str,
    registered: bool,
) -> Result<(), ExtensionError> {
    let root = open_root(root, ExtensionError::Io)?;
    let extension = root.open_dir_nofollow(id).map_err(|_| ExtensionError::Io)?;
    let metadata = match extension.symlink_metadata(version) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(_) => return Err(ExtensionError::Io),
    };
    if registered || is_link(&metadata) || !metadata.is_dir() {
        return Err(ExtensionError::InvalidSource);
    }
    extension
        .open_dir_nofollow(version)
        .map_err(|_| ExtensionError::Io)?
        .remove_open_dir_all()
        .map_err(|_| ExtensionError::Io)
}

/// Copies into a fresh staging directory owned by the caller. The manifest is parsed
/// from those staged bytes, so the approval describes exactly what would be installed.
pub(crate) fn stage(source: &Path, staging: &Path) -> Result<manifest::Manifest, ExtensionError> {
    let source = open_root(source, ExtensionError::InvalidSource)?;
    let staging = open_root(staging, ExtensionError::Io)?;
    if staging
        .entries()
        .map_err(|_| ExtensionError::Io)?
        .next()
        .is_some()
    {
        return Err(ExtensionError::Io);
    }
    let result = (|| {
        copy_directory(&source, &staging, &mut Budget::default())?;
        let bytes = staging
            .read(MANIFEST)
            .map_err(|_| ExtensionError::InvalidManifest)?;
        manifest::parse(&bytes)
    })();
    if result.is_err() {
        clear(&staging).map_err(|_| ExtensionError::Io)?;
    }
    result
}

fn open_root(path: &Path, error: ExtensionError) -> Result<Dir, ExtensionError> {
    let name = path.file_name().ok_or(error)?;
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .ok_or(error)?;
    let parent = Dir::open_ambient_dir(parent, ambient_authority()).map_err(|_| error)?;
    let metadata = parent.symlink_metadata(name).map_err(|_| error)?;
    if is_link(&metadata) {
        return Err(ExtensionError::UnsafeEntry);
    }
    parent.open_dir_nofollow(name).map_err(|_| error)
}

fn is_link(metadata: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use cap_std::fs::MetadataExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return true;
        }
    }
    metadata.is_symlink()
}

fn shared_file(metadata: &Metadata) -> bool {
    #[cfg(unix)]
    {
        use cap_std::fs::MetadataExt;
        metadata.nlink() != 1
    }
    #[cfg(not(unix))]
    {
        let _ = metadata;
        false
    }
}

#[derive(Default)]
struct Budget {
    entries: usize,
    bytes: u64,
}

fn copy_directory(source: &Dir, staging: &Dir, budget: &mut Budget) -> Result<(), ExtensionError> {
    for entry in source.entries().map_err(|_| ExtensionError::Io)? {
        budget.entries += 1;
        if budget.entries > MAX_ENTRIES {
            return Err(ExtensionError::TooLarge);
        }
        let name = entry.map_err(|_| ExtensionError::Io)?.file_name();
        let name = name.to_str().ok_or(ExtensionError::UnsafeEntry)?;
        let mut parts = Path::new(name).components();
        if !matches!(parts.next(), Some(Component::Normal(_)))
            || parts.next().is_some()
            || name.contains(['\\', ':'])
        {
            return Err(ExtensionError::UnsafeEntry);
        }
        let metadata = source
            .symlink_metadata(name)
            .map_err(|_| ExtensionError::UnsafeEntry)?;
        if is_link(&metadata) {
            return Err(ExtensionError::UnsafeEntry);
        }
        if metadata.is_dir() {
            let child = source
                .open_dir_nofollow(name)
                .map_err(|_| ExtensionError::UnsafeEntry)?;
            staging.create_dir(name).map_err(|_| ExtensionError::Io)?;
            let destination = staging
                .open_dir_nofollow(name)
                .map_err(|_| ExtensionError::Io)?;
            copy_directory(&child, &destination, budget)?;
        } else if metadata.is_file() {
            copy_file(source, staging, name, budget)?;
        } else {
            return Err(ExtensionError::UnsafeEntry);
        }
    }
    Ok(())
}

fn copy_file(
    source: &Dir,
    staging: &Dir,
    name: &str,
    budget: &mut Budget,
) -> Result<(), ExtensionError> {
    let mut options = OpenOptions::new();
    options.read(true).follow(FollowSymlinks::No);
    #[cfg(unix)]
    {
        use cap_std::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NONBLOCK);
    }
    let input = source
        .open_with(name, &options)
        .map_err(|_| ExtensionError::UnsafeEntry)?;
    let metadata = input.metadata().map_err(|_| ExtensionError::UnsafeEntry)?;
    if !metadata.is_file() || is_link(&metadata) || shared_file(&metadata) {
        return Err(ExtensionError::UnsafeEntry);
    }
    let mut output = staging
        .open_with(name, OpenOptions::new().write(true).create_new(true))
        .map_err(|_| ExtensionError::Io)?;
    let count = io::copy(&mut input.take(MAX_BYTES - budget.bytes + 1), &mut output)
        .map_err(|_| ExtensionError::Io)?;
    budget.bytes += count;
    if budget.bytes > MAX_BYTES {
        return Err(ExtensionError::TooLarge);
    }
    output.flush().map_err(|_| ExtensionError::Io)
}

fn clear(staging: &Dir) -> io::Result<()> {
    for entry in staging.entries()? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            staging.remove_dir_all(entry.file_name())?;
        } else {
            staging.remove_file(entry.file_name())?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn source() -> tempfile::TempDir {
        let source = tempfile::tempdir().unwrap();
        fs::write(source.path().join(MANIFEST), br#"{"manifestVersion":1,"id":"demo.theme","version":"1.0.0","displayName":"Demo","capabilities":{}}"#).unwrap();
        source
    }

    #[test]
    fn stages_a_folder_and_rejects_a_file_source() {
        let source = source();
        let destination = tempfile::tempdir().unwrap();
        assert_eq!(
            stage(source.path(), destination.path()).unwrap().id,
            "demo.theme"
        );
        assert_eq!(
            stage(&source.path().join(MANIFEST), destination.path()),
            Err(ExtensionError::InvalidSource)
        );
    }

    #[test]
    fn entry_and_byte_limits_leave_staging_empty() {
        let source = source();
        let destination = tempfile::tempdir().unwrap();
        let large = source.path().join("large");
        fs::File::create(&large)
            .unwrap()
            .set_len(MAX_BYTES + 1)
            .unwrap();
        assert_eq!(
            stage(source.path(), destination.path()),
            Err(ExtensionError::TooLarge)
        );
        fs::remove_file(large).unwrap();
        assert_eq!(fs::read_dir(destination.path()).unwrap().count(), 0);
        for index in 0..MAX_ENTRIES {
            fs::File::create(source.path().join(index.to_string())).unwrap();
        }
        assert_eq!(
            stage(source.path(), destination.path()),
            Err(ExtensionError::TooLarge)
        );
        assert_eq!(fs::read_dir(destination.path()).unwrap().count(), 0);
    }

    #[cfg(unix)]
    #[test]
    fn orphan_cleanup_refuses_linked_destinations() {
        use std::os::unix::fs::symlink;

        let root = tempfile::tempdir().unwrap();
        let outside = source();
        let extension = root.path().join("demo.theme");
        fs::create_dir(&extension).unwrap();
        let destination = extension.join("1.0.0");
        symlink(outside.path(), &destination).unwrap();

        assert_eq!(
            clear_orphan(root.path(), "demo.theme", "1.0.0", false),
            Err(ExtensionError::InvalidSource)
        );
        assert!(destination.symlink_metadata().unwrap().is_symlink());
        assert!(outside.path().join(MANIFEST).is_file());
    }

    #[cfg(unix)]
    #[test]
    fn refuses_linked_roots_manifests_files_and_directories() {
        use std::os::unix::fs::symlink;

        let destination = tempfile::tempdir().unwrap();
        let outside = source();
        let linked_source = tempfile::tempdir().unwrap();
        let root_link = linked_source.path().join("source");
        symlink(outside.path(), &root_link).unwrap();
        assert_eq!(
            stage(&root_link, destination.path()),
            Err(ExtensionError::UnsafeEntry)
        );

        for (name, target) in [
            (MANIFEST, outside.path().join(MANIFEST)),
            ("linked-file", outside.path().join(MANIFEST)),
            ("linked-dir", outside.path().to_owned()),
        ] {
            let source = source();
            let path = source.path().join(name);
            if name == MANIFEST {
                fs::remove_file(&path).unwrap();
            }
            symlink(target, path).unwrap();
            assert_eq!(
                stage(source.path(), destination.path()),
                Err(ExtensionError::UnsafeEntry)
            );
            assert_eq!(fs::read_dir(destination.path()).unwrap().count(), 0);
        }
    }
}
