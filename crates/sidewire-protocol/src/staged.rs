//! File receiver shared by desktop pulls and native device pushes.
//! A canceled future drops only its own staging file. Publication is always
//! a single same-directory rename, never an unlink followed by a copy.
use anyhow::{Context, Result, bail};
use std::{
    fs, io,
    path::{Path, PathBuf},
};
use tokio::io::AsyncWriteExt;

pub struct StagedFile {
    destination: PathBuf,
    temporary: PathBuf,
    published: bool,
}

fn regular_file(path: &Path) -> Result<Option<fs::Metadata>> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if !metadata.is_file() => bail!("{} is not a regular file", path.display()),
        Ok(metadata) if metadata.permissions().readonly() => {
            bail!("{} is read-only", path.display())
        }
        Ok(metadata) => Ok(Some(metadata)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("inspect {}", path.display())),
    }
}

impl StagedFile {
    pub async fn create(destination: &Path, nonce: u128) -> Result<(Self, tokio::fs::File)> {
        let destination = destination.to_owned();
        tokio::task::spawn_blocking(move || {
            let original = regular_file(&destination)?;
            let temporary = destination.with_file_name(format!(".sidewire-{nonce:032x}.part"));
            let mut options = fs::OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(unix)]
            if original.is_some() {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600);
            }
            #[cfg(not(unix))]
            let _ = original;
            let file = options
                .open(&temporary)
                .with_context(|| format!("stage {}", destination.display()))?;
            let staged = Self {
                destination,
                temporary,
                published: false,
            };
            Ok((staged, tokio::fs::File::from_std(file)))
        })
        .await?
    }

    pub async fn commit(mut self, mut file: tokio::fs::File) -> Result<()> {
        file.flush().await?;
        let file = file.into_std().await;
        tokio::task::spawn_blocking(move || {
            if let Some(original) = regular_file(&self.destination)? {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::{MetadataExt, PermissionsExt, fchown};
                    let current = file.metadata()?;
                    if (original.uid(), original.gid()) != (current.uid(), current.gid()) {
                        fchown(&file, Some(original.uid()), Some(original.gid()))
                            .context("preserve destination owner")?;
                    }
                    let mode = original.mode() & 0o777;
                    if current.mode() & 0o777 != mode {
                        file.set_permissions(fs::Permissions::from_mode(mode))
                            .context("preserve destination permissions")?;
                    }
                }
                #[cfg(not(unix))]
                let _ = original;
            }
            drop(file);
            fs::rename(&self.temporary, &self.destination)
                .with_context(|| format!("replace {}", self.destination.display()))?;
            self.published = true;
            drop(self);
            Ok(())
        })
        .await?
    }
}

impl Drop for StagedFile {
    fn drop(&mut self) {
        if !self.published {
            let _ = fs::remove_file(&self.temporary);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn interrupted_or_colliding_writes_keep_original_and_other_staging_files() {
        let directory = std::env::temp_dir().join(format!("sidewire-stage-{}", std::process::id()));
        fs::create_dir(&directory).unwrap();
        let path = directory.join("피아노 타일.apks");
        fs::write(&path, b"old").unwrap();
        let (a, mut file) = StagedFile::create(&path, 101).await.unwrap();
        file.write_all(b"partial").await.unwrap();
        assert!(StagedFile::create(&path, 101).await.is_err());
        let (b, mut second) = StagedFile::create(&path, 102).await.unwrap();
        second.write_all(b"new").await.unwrap();
        drop(file);
        drop(a);
        assert_eq!(fs::read(&path).unwrap(), b"old");
        b.commit(second).await.unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"new");
        let (empty, file) = StagedFile::create(&path, 103).await.unwrap();
        empty.commit(file).await.unwrap();
        assert!(fs::read(&path).unwrap().is_empty());
        assert_eq!(fs::read_dir(&directory).unwrap().count(), 1);
        assert!(StagedFile::create(&directory, 123).await.is_err());
        fs::remove_file(path).unwrap();
        fs::remove_dir(directory).unwrap();
    }
}
