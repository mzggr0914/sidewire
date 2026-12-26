use super::*;
use std::path::Path;
use tokio::{
    io::AsyncWrite,
    sync::{mpsc, watch},
};

// The shell UID must own every operation on a shell transfer, including
// create, cleanup and rename. EOF from the pipe alone never authorizes commit.
const PREPARE: &str = r#"
set -eC
if [ -L "$1" ] || { [ -e "$1" ] && { [ ! -f "$1" ] || [ ! -w "$1" ]; }; }; then
    echo "not a writable regular file: $1" >&2
    exit 1
fi
if [ -e "$1" ]; then umask 077; fi
exec 3>"$2"
printf R
exec /system/bin/cat >&3
"#;

const COMMIT: &str = r#"
set -e
[ -f "$2" ] && [ ! -L "$2" ] && [ ! -L "$1" ] || exit 1
if [ -e "$1" ]; then
    [ -f "$1" ] && [ -w "$1" ] || exit 1
    old=$(/system/bin/stat -c '%u:%g' -- "$1")
    new=$(/system/bin/stat -c '%u:%g' -- "$2")
    [ "$old" = "$new" ] || { echo "cannot preserve owner" >&2; exit 1; }
    old=$(/system/bin/ls -Zd -- "$1")
    new=$(/system/bin/ls -Zd -- "$2")
    [ "${old%% *}" = "${new%% *}" ] || { echo "cannot preserve SELinux context" >&2; exit 1; }
    mode=$(/system/bin/stat -c '%a' -- "$1")
    current=$(/system/bin/stat -c '%a' -- "$2")
    if [ "$current" != "$mode" ]; then
        /system/bin/chmod -- "$(printf '%o' "$((0$mode & 0777))")" "$2"
    fi
fi
exec /system/bin/mv -fT -- "$2" "$1"
"#;

fn shell_command(script: &str, dest: &str, temp: &str) -> Command {
    // In Linux tests exercise the same scripts against the host's POSIX tools.
    #[cfg(all(test, target_os = "linux"))]
    let (shell, script) = ("/bin/sh", script.replace("/system/bin/", "/usr/bin/"));
    #[cfg(not(all(test, target_os = "linux")))]
    let (shell, script) = ("/system/bin/sh", script.to_owned());
    let mut command = command_for_identity(
        shell,
        &[
            "-c".into(),
            script,
            "sidewire-push".into(),
            dest.into(),
            temp.into(),
        ],
        ExecIdentity::Shell,
    );
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    command
}

async fn receive(
    writer: &MuxWriter,
    stream_id: u32,
    inbox: &mut mpsc::Receiver<Frame>,
    output: &mut (impl AsyncWrite + Unpin),
) -> Result<()> {
    writer
        .send(&frame(
            FrameKind::FileMeta,
            stream_id,
            &FileMeta { size: 0 },
        )?)
        .await?;
    writer
        .send_window_update(stream_id, FILE_FLOW_WINDOW)
        .await?;
    let mut consumed = 0;
    loop {
        let incoming = inbox
            .recv()
            .await
            .context("device connection closed during push")?;
        if incoming.stream_id != stream_id {
            bail!("unexpected stream {} during push", incoming.stream_id);
        }
        match incoming.kind {
            FrameKind::FileChunk => {
                output.write_all(&incoming.payload).await?;
                account_file_window(writer, stream_id, &mut consumed, incoming.payload.len())
                    .await?;
            }
            FrameKind::FileEnd => return Ok(()),
            _ => bail!("unexpected frame {:?} during push", incoming.kind),
        }
    }
}

async fn shell_push(
    writer: &MuxWriter,
    stream_id: u32,
    inbox: &mut mpsc::Receiver<Frame>,
    cancel: &mut watch::Receiver<bool>,
    dest: &str,
) -> Result<()> {
    let temp =
        Path::new(dest).with_file_name(format!(".sidewire-{:032x}.part", rand::random::<u128>()));
    let temp = temp.to_str().context("invalid temporary path")?;
    let mut child = shell_command(PREPARE, dest, temp)
        .stdin(Stdio::piped())
        .spawn()?;
    let mut input = child.stdin.take().context("push child stdin unavailable")?;
    let mut ready = child
        .stdout
        .take()
        .context("push child stdout unavailable")?;
    if ready.read_u8().await.ok() != Some(b'R') {
        drop(input);
        let output = child.wait_with_output().await?;
        bail!(
            "could not stage file: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    drop(ready);

    let result: Result<()> = async {
        let transfer = tokio::select! {
            biased;
            _ = wait_for_stream_cancel(cancel) => Err(anyhow::anyhow!("stream {stream_id} canceled")),
            result = receive(writer, stream_id, inbox, &mut input) => result,
        };
        drop(input);
        if transfer.is_err() {
            let _ = child.start_kill();
        }
        let output = child.wait_with_output().await?;
        if !output.status.success() && !output.stderr.is_empty() {
            bail!("{}", String::from_utf8_lossy(&output.stderr).trim());
        }
        transfer?;
        if !output.status.success() || *cancel.borrow() {
            bail!("upload canceled or writer failed");
        }
        let commit = shell_command(COMMIT, dest, temp).output().await?;
        if !commit.status.success() {
            bail!("replace destination: {}", String::from_utf8_lossy(&commit.stderr).trim());
        }
        Ok(())
    }.await;
    if result.is_err() {
        let _ = shell_command("exec /system/bin/rm -f -- \"$2\"", dest, temp)
            .output()
            .await;
    }
    result
}

#[cfg(target_os = "android")]
fn preserve_android_context(path: &str, staged: &tokio::fs::File) -> Result<()> {
    use std::{ffi::CString, io, os::fd::AsRawFd};
    let path = CString::new(path)?;
    let name = c"security.selinux";
    let mut label = [0u8; 4096];
    let mut current = [0u8; 4096];
    // Both buffers remain live for the duration of the xattr syscalls. Use
    // the open staging FD so a path substitution cannot redirect a relabel.
    let len = unsafe {
        libc::lgetxattr(
            path.as_ptr(),
            name.as_ptr(),
            label.as_mut_ptr().cast(),
            label.len(),
        )
    };
    if len < 0 {
        let error = io::Error::last_os_error();
        if matches!(
            error.raw_os_error(),
            Some(libc::ENOENT | libc::ENODATA | libc::ENOTSUP)
        ) {
            return Ok(());
        }
        return Err(error).context("read destination SELinux context");
    }
    let fd = staged.as_raw_fd();
    let got = unsafe {
        libc::fgetxattr(
            fd,
            name.as_ptr(),
            current.as_mut_ptr().cast(),
            current.len(),
        )
    };
    if got == len && current[..len as usize] == label[..len as usize] {
        return Ok(());
    }
    if unsafe { libc::fsetxattr(fd, name.as_ptr(), label.as_ptr().cast(), len as usize, 0) } < 0 {
        return Err(io::Error::last_os_error()).context("preserve destination SELinux context");
    }
    Ok(())
}

pub(super) async fn handle_push(
    writer: &MuxWriter,
    stream_id: u32,
    payload: &[u8],
    inbox: &mut mpsc::Receiver<Frame>,
    mut cancel: watch::Receiver<bool>,
) -> Result<()> {
    let request: FilePushRequest = decode(payload)?;
    let path = Path::new(&request.path);
    if path.file_name().is_none() || request.path.ends_with('/') {
        bail!("invalid push destination {}", request.path);
    }
    match request.identity {
        ExecIdentity::Root => {
            let (stage, mut file) =
                sidewire_protocol::staged::StagedFile::create(path, rand::random()).await?;
            tokio::select! {
                biased;
                _ = wait_for_stream_cancel(&mut cancel) => bail!("stream {stream_id} canceled"),
                result = receive(writer, stream_id, inbox, &mut file) => result?,
            }
            file.flush().await?;
            if *cancel.borrow() {
                bail!("stream {stream_id} canceled");
            }
            #[cfg(target_os = "android")]
            preserve_android_context(&request.path, &file)?;
            stage.commit(file).await?;
        }
        ExecIdentity::Shell => {
            shell_push(writer, stream_id, inbox, &mut cancel, &request.path)
                .await
                .map_err(|error| anyhow::anyhow!("write {}: {error:#}", request.path))?;
        }
    }
    writer.send_raw(FrameKind::FileEnd, stream_id, &[]).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use sidewire_protocol::{encode, raw_frame, read_frame};

    async fn exercise_push(identity: ExecIdentity) {
        let dir =
            std::env::temp_dir().join(format!("sidewire-stage-{:032x}", rand::random::<u128>()));
        fs::create_dir(&dir).unwrap();
        let path = dir.join("피아노 타일 '2'.apks");
        fs::write(&path, b"keep me").unwrap();
        let payload = encode(&FilePushRequest {
            path: path.to_string_lossy().into(),
            identity,
        })
        .unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let (client, peer) = tokio::join!(
            TcpStream::connect(listener.local_addr().unwrap()),
            listener.accept()
        );
        let (_read, write) = client.unwrap().into_split();
        let mut peer = peer.unwrap().0;
        let writer = MuxWriter::new(write, None, true, true, false);
        let block = vec![0x57; FILE_BUFFER_SIZE];
        for cancel in [true, false] {
            let (tx, mut rx) = mpsc::channel(4);
            let (stop, canceled) = watch::channel(false);
            let side = handle_push(&writer, 1, &payload, &mut rx, canceled);
            let send = async {
                assert_eq!(
                    read_frame(&mut peer).await.unwrap().kind,
                    FrameKind::FileMeta
                );
                assert_eq!(
                    read_frame(&mut peer).await.unwrap().kind,
                    FrameKind::StreamWindowUpdate
                );
                for _ in 0..2 {
                    tx.send(raw_frame(FrameKind::FileChunk, 1, block.clone()))
                        .await
                        .unwrap();
                }
                assert_eq!(
                    read_frame(&mut peer).await.unwrap().kind,
                    FrameKind::StreamWindowUpdate
                );
                assert_eq!(fs::read(&path).unwrap(), b"keep me");
                if cancel {
                    stop.send(true).unwrap();
                } else {
                    tx.send(raw_frame(FrameKind::FileEnd, 1, vec![]))
                        .await
                        .unwrap();
                    assert_eq!(
                        read_frame(&mut peer).await.unwrap().kind,
                        FrameKind::FileEnd
                    );
                    assert_eq!(fs::read(&path).unwrap(), block.repeat(2));
                }
            };
            let (result, ()) = tokio::join!(side, send);
            assert_eq!(result.is_err(), cancel, "{result:?}");
            assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
        }
        fs::remove_file(path).unwrap();
        fs::remove_dir(dir).unwrap();
    }

    #[tokio::test]
    async fn native_push_only_replaces_after_file_end() {
        tokio::time::timeout(Duration::from_secs(5), exercise_push(ExecIdentity::Root))
            .await
            .unwrap();
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn shell_push_only_replaces_after_file_end() {
        tokio::time::timeout(Duration::from_secs(5), exercise_push(ExecIdentity::Shell))
            .await
            .unwrap();
    }
}
