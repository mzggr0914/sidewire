use super::*;

pub(super) async fn request_control(
    control: &str,
    request: &ControlRequest,
) -> Result<ControlResponse> {
    request_with_progress(control, request, None).await
}

pub(super) async fn request_with_progress(
    control: &str,
    request: &ControlRequest,
    progress: Option<&mut progress::FileMeter>,
) -> Result<ControlResponse> {
    let mut stream = crate::control::connect(control).await?;
    let mut encoded = serde_json::to_vec(request)?;
    encoded.push(b'\n');
    stream.write_all(&encoded).await?;
    stream.flush().await?;

    read_response(BufReader::new(stream), progress).await
}

async fn read_response(
    mut reader: impl AsyncBufReadExt + Unpin,
    mut progress: Option<&mut progress::FileMeter>,
) -> Result<ControlResponse> {
    let mut line = String::new();
    loop {
        line.clear();
        if reader.read_line(&mut line).await? == 0 {
            bail!("SideWire server closed control connection");
        }
        match serde_json::from_str(&line)? {
            ControlResponse::Progress { bytes, total } => {
                progress
                    .as_mut()
                    .context("unexpected transfer progress")?
                    .update(bytes, total);
            }
            response => return Ok(response),
        }
    }
}

pub(super) async fn list_devices(control: &str) -> Result<Vec<server::DeviceInfo>> {
    match request_control(control, &ControlRequest::Devices).await? {
        ControlResponse::Devices { devices } => Ok(devices),
        ControlResponse::Error { message } => bail!(message),
        _ => bail!("unexpected server response"),
    }
}

fn selector_matches(device: &server::DeviceInfo, selector: &str) -> bool {
    let compact = selector.replace('-', "").to_ascii_lowercase();
    let id_match = compact.len() >= 4
        && compact.bytes().all(|byte| byte.is_ascii_hexdigit())
        && device.id.starts_with(&compact);
    id_match || device.name.eq_ignore_ascii_case(selector)
}

fn select_device<'a>(
    devices: &'a [server::DeviceInfo],
    selector: Option<&str>,
) -> Result<&'a server::DeviceInfo> {
    if let Some(selector) = selector {
        let matches: Vec<_> = devices
            .iter()
            .filter(|device| selector_matches(device, selector))
            .collect();
        return match matches.len() {
            1 => Ok(matches[0]),
            0 => bail!("device selector '{selector}' did not match any connected device"),
            _ => bail!("device selector '{selector}' is ambiguous; use an ID prefix"),
        };
    }
    match devices.len() {
        0 => bail!("no SideWire devices connected"),
        1 => Ok(&devices[0]),
        _ => bail!(
            "multiple devices connected; select one with -s <name-or-id> or configure default-device"
        ),
    }
}

pub(super) async fn run_devices(control: &str, config: &crate::config::AppConfig) -> Result<()> {
    let devices = list_devices(control).await?;
    if devices.is_empty() {
        println!("No devices connected.");
        return Ok(());
    }
    let default_matches = config.default_device.as_deref().map(|selector| {
        devices
            .iter()
            .filter(|device| selector_matches(device, selector))
            .count()
    });
    println!("DEFAULT\tID\tNAME\tMODE\tSECURITY\tPROTOCOL\tPEER");
    for device in devices {
        let is_default = config.default_device.as_deref().is_some_and(|selector| {
            default_matches == Some(1) && selector_matches(&device, selector)
        });
        println!(
            "{}\t{}\t{}\t{}\t{}\t{}\t{}",
            if is_default { "*" } else { "" },
            &device.id[..8],
            device.name,
            device.mode,
            device.security,
            device.protocol,
            device.peer
        );
    }
    Ok(())
}

pub(super) async fn run_wait_for_device(
    control: &str,
    selector: Option<String>,
    timeout_secs: u64,
) -> Result<()> {
    let started = tokio::time::Instant::now();
    let timeout = (timeout_secs != 0).then(|| tokio::time::Duration::from_secs(timeout_secs));
    loop {
        let last_error = match list_devices(control).await {
            Ok(devices) => {
                let selected = if selector.is_some() {
                    select_device(&devices, selector.as_deref())
                } else {
                    devices.first().context("no device connected")
                };
                match selected {
                    Ok(device) => {
                        println!("{}\t{}\t{}", &device.id[..8], device.name, device.peer);
                        return Ok(());
                    }
                    Err(error) => error.to_string(),
                }
            }
            Err(error) => error.to_string(),
        };
        if timeout.is_some_and(|limit| started.elapsed() >= limit) {
            bail!("timed out waiting for SideWire device: {last_error}");
        }
        tokio::time::sleep(tokio::time::Duration::from_millis(250)).await;
    }
}

pub(super) async fn run_doctor(
    control: &str,
    selector: Option<String>,
    app_config: &crate::config::AppConfig,
) -> Result<()> {
    println!("SideWire CLI\t{}", env!("CARGO_PKG_VERSION"));
    println!(
        "Protocol\t{}",
        sidewire_protocol::protocol_label(sidewire_protocol::VERSION)
    );
    println!("Control IPC\t{} ({control})", crate::control::kind());
    println!("Config\t{}", crate::config::config_path()?.display());
    println!(
        "Configured connect\t{}",
        app_config.connect.as_deref().unwrap_or("(none)")
    );
    println!(
        "Default device\t{}",
        app_config.default_device.as_deref().unwrap_or("(none)")
    );
    let devices = list_devices(control).await?;
    let device = select_device(&devices, selector.as_deref())?;
    let exact = device.id.clone();
    println!("Device\t{} [{}]", device.name, &device.id[..8]);
    println!("Mode\t{}", device.mode);
    println!("Security\t{}", device.security);
    if device.security == "secure" {
        let id = sidewire_protocol::DeviceId::parse(&device.id)?;
        let paired = crate::trust::device_secret(id)?.is_some();
        println!(
            "Authentication\t{}",
            if paired {
                "paired"
            } else {
                "missing-local-trust"
            }
        );
        println!("Transport crypto\tNoise NNpsk0 / 25519 / ChaChaPoly / BLAKE2s");
    } else {
        println!("Authentication\tdisabled");
        println!("Transport crypto\tdisabled");
    }
    println!("Protocol negotiated\t{}", device.protocol);
    println!(
        "Capabilities\t{}",
        sidewire_protocol::capabilities::display(device.capabilities)
    );
    println!("Peer\t{}", device.peer);

    match request_control(
        control,
        &ControlRequest::Ping {
            device: Some(exact.clone()),
        },
    )
    .await?
    {
        ControlResponse::Pong { latency_ms } => println!("Round trip\t{latency_ms} ms"),
        ControlResponse::Error { message } => bail!(message),
        _ => bail!("unexpected ping response"),
    }
    let (model, _, model_code) = exec_control(
        control,
        Some(exact.clone()),
        RunAs::Shell,
        "/system/bin/getprop",
        vec!["ro.product.model".into()],
    )
    .await?;
    let (android, _, android_code) = exec_control(
        control,
        Some(exact.clone()),
        RunAs::Shell,
        "/system/bin/getprop",
        vec!["ro.build.version.release".into()],
    )
    .await?;
    if model_code == Some(0) {
        println!("Model\t{}", model.trim());
    }
    if android_code == Some(0) {
        println!("Android\t{}", android.trim());
    }
    let (_, _, shell_code) = exec_control(
        control,
        Some(exact.clone()),
        RunAs::Shell,
        "/system/bin/id",
        Vec::new(),
    )
    .await?;
    println!(
        "Shell identity\t{}",
        if shell_code == Some(0) { "OK" } else { "FAIL" }
    );
    let root_ok = exec_control(
        control,
        Some(exact),
        RunAs::Root,
        "/system/bin/id",
        Vec::new(),
    )
    .await
    .is_ok_and(|(_, _, code)| code == Some(0));
    println!("Root identity\t{}", if root_ok { "OK" } else { "FAIL" });
    Ok(())
}

pub(super) async fn run_exec_all(
    control: &str,
    run_as: RunAs,
    program: String,
    args: Vec<String>,
) -> Result<()> {
    let devices = list_devices(control).await?;
    if devices.is_empty() {
        bail!("no SideWire devices connected");
    }
    let mut tasks = tokio::task::JoinSet::new();
    for device in devices {
        let control = control.to_owned();
        let program = program.clone();
        let args = args.clone();
        tasks.spawn(async move {
            let result =
                exec_control(&control, Some(device.id.clone()), run_as, &program, args).await;
            (device, result)
        });
    }
    let mut failed = false;
    while let Some(joined) = tasks.join_next().await {
        let (device, result) = joined?;
        println!("== {} [{}] ==", device.name, &device.id[..8]);
        match result {
            Ok((stdout, stderr, code)) => {
                print!("{stdout}");
                eprint!("{stderr}");
                if code.unwrap_or(1) != 0 {
                    eprintln!("[{}] remote exit code {:?}", device.name, code);
                    failed = true;
                }
            }
            Err(error) => {
                eprintln!("[{}] {error}", device.name);
                failed = true;
            }
        }
    }
    if failed {
        bail!("one or more devices failed");
    }
    Ok(())
}

pub(super) async fn run_exec_client(
    control: &str,
    device: Option<String>,
    run_as: RunAs,
    program: String,
    args: Vec<String>,
) -> Result<()> {
    let request = ControlRequest::ExecStream {
        device,
        program,
        args,
        cwd: None,
        run_as,
    };
    let mut stream = crate::control::connect(control).await?;
    let mut encoded = serde_json::to_vec(&request)?;
    encoded.push(b'\n');
    stream.write_all(&encoded).await?;

    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader.read_line(&mut line).await?;
    match serde_json::from_str::<ControlResponse>(line.trim_end())? {
        ControlResponse::Ok { .. } => {}
        ControlResponse::Error { message } => bail!(message),
        _ => bail!("unexpected exec stream response"),
    }

    let mut stdout = crate::console_output::StreamOutput::stdout();
    let mut stderr = crate::console_output::StreamOutput::stderr();
    loop {
        let incoming = read_frame(&mut reader).await?;
        match incoming.kind {
            FrameKind::ExecStdout => {
                stdout.write_chunk(&incoming.payload)?;
            }
            FrameKind::ExecStderr => {
                stderr.write_chunk(&incoming.payload)?;
            }
            FrameKind::ExecExit => {
                stdout.finish()?;
                stderr.finish()?;
                let exit: ExecExit = decode(&incoming.payload)?;
                if exit.code.unwrap_or(1) != 0 {
                    bail!("remote exit code {:?}", exit.code);
                }
                return Ok(());
            }
            FrameKind::Error => bail!(
                "remote error: {}",
                String::from_utf8_lossy(&incoming.payload)
            ),
            kind => bail!("unexpected exec stream frame {kind:?}"),
        }
    }
}
fn parse_tcp_spec(value: &str) -> Result<u16> {
    let raw = value.strip_prefix("tcp:").unwrap_or(value);
    raw.parse::<u16>()
        .with_context(|| format!("invalid tcp endpoint '{value}'"))
}

fn absolute_output(path: PathBuf) -> Result<PathBuf> {
    if path.is_absolute() {
        Ok(path)
    } else {
        Ok(std::env::current_dir()?.join(path))
    }
}

pub(super) async fn exec_control(
    control: &str,
    device: Option<String>,
    run_as: RunAs,
    program: &str,
    args: Vec<String>,
) -> Result<(String, String, Option<i32>)> {
    let request = ControlRequest::Exec {
        device,
        program: program.into(),
        args,
        cwd: None,
        run_as,
    };
    match request_control(control, &request).await? {
        ControlResponse::Exec {
            stdout,
            stderr,
            code,
        } => Ok((stdout, stderr, code)),
        ControlResponse::Error { message } => bail!(message),
        _ => bail!("unexpected server response"),
    }
}

pub(super) async fn run_exec_checked(
    control: &str,
    device: Option<String>,
    run_as: RunAs,
    program: &str,
    args: Vec<String>,
) -> Result<()> {
    let (stdout, stderr, code) = exec_control(control, device, run_as, program, args).await?;
    print!("{stdout}");
    eprint!("{stderr}");
    if code.unwrap_or(1) != 0 {
        bail!("remote exit code {:?}", code);
    }
    Ok(())
}

pub(super) async fn run_install(
    control: &str,
    device: Option<String>,
    run_as: RunAs,
    allow_test: bool,
    apk: PathBuf,
    no_progress: bool,
) -> Result<()> {
    let local = tokio::fs::canonicalize(apk).await?;
    let remote = format!(
        "/data/local/tmp/sidewire-install-{:016x}.apk",
        rand::random::<u64>()
    );
    let mut display = progress::Display::new(no_progress);
    let meter = display.meter(format!(
        "Upload {}",
        local.file_name().unwrap_or_default().to_string_lossy()
    ));
    meter.plan(1, Some(tokio::fs::metadata(&local).await?.len()));
    let bytes = display
        .run(transfer::push_file(
            control,
            device.clone(),
            run_as,
            &local,
            remote.clone(),
            &meter,
        ))
        .await?;
    println!("pushed {bytes} bytes");
    let mut args = vec!["install".into(), "-r".into()];
    if allow_test {
        args.push("-t".into());
    }
    args.push(remote.clone());
    let result = tokio::select! {
        result = exec_control(control, device.clone(), run_as, "/system/bin/pm", args) => result,
        signal = tokio::signal::ctrl_c() => {
            signal?;
            Err(anyhow::anyhow!("installation interrupted"))
        }
    };
    let _ = exec_control(
        control,
        device,
        run_as,
        "/system/bin/rm",
        vec!["-f".into(), remote],
    )
    .await;
    let (stdout, stderr, code) = result?;
    print!("{stdout}");
    eprint!("{stderr}");
    if code.unwrap_or(1) != 0 {
        if !allow_test
            && (stdout.contains("INSTALL_FAILED_TEST_ONLY")
                || stderr.contains("INSTALL_FAILED_TEST_ONLY"))
        {
            bail!(
                "install failed with exit code {:?}; retry with sidewire install -t <APK> to allow test-only APKs",
                code
            );
        }
        bail!("install failed with exit code {:?}", code);
    }
    Ok(())
}

pub(super) async fn run_logcat(
    control: &str,
    device: Option<String>,
    run_as: RunAs,
    clear: bool,
    args: Vec<String>,
) -> Result<()> {
    if clear {
        return run_exec_checked(
            control,
            device,
            run_as,
            "/system/bin/logcat",
            vec!["-c".into()],
        )
        .await;
    }
    pty::run_pty_client(control, device, run_as, "/system/bin/logcat".into(), args).await
}
pub(super) async fn run_forward(
    control: &str,
    device: Option<String>,
    local: String,
    remote: String,
) -> Result<()> {
    let request = ControlRequest::Forward {
        device,
        local_port: parse_tcp_spec(&local)?,
        remote_port: parse_tcp_spec(&remote)?,
    };
    match request_control(control, &request).await? {
        ControlResponse::Ok { message } => {
            println!("{message}");
            Ok(())
        }
        ControlResponse::Error { message } => bail!(message),
        _ => bail!("unexpected server response"),
    }
}

pub(super) async fn run_reverse(
    control: &str,
    device: Option<String>,
    remote: String,
    local: String,
) -> Result<()> {
    let request = ControlRequest::Reverse {
        device,
        device_port: parse_tcp_spec(&remote)?,
        host_port: parse_tcp_spec(&local)?,
    };
    match request_control(control, &request).await? {
        ControlResponse::Ok { message } => {
            println!("{message}");
            Ok(())
        }
        ControlResponse::Error { message } => bail!(message),
        _ => bail!("unexpected server response"),
    }
}

pub(super) async fn run_reboot(
    control: &str,
    device: Option<String>,
    run_as: RunAs,
    target: Option<String>,
) -> Result<()> {
    let args = target.into_iter().collect();
    run_exec_checked(control, device, run_as, "/system/bin/reboot", args).await
}

pub(super) async fn run_screencap(
    control: &str,
    device: Option<String>,
    run_as: RunAs,
    output: PathBuf,
) -> Result<()> {
    let remote = format!(
        "/data/local/tmp/sidewire-screencap-{:016x}.png",
        rand::random::<u64>()
    );
    let (_, stderr, code) = exec_control(
        control,
        device.clone(),
        run_as,
        "/system/bin/screencap",
        vec!["-p".into(), remote.clone()],
    )
    .await?;
    if code.unwrap_or(1) != 0 {
        eprint!("{stderr}");
        bail!("screencap failed");
    }
    let local = absolute_output(output)?;
    let pull = ControlRequest::Pull {
        progress: false,
        device: device.clone(),
        remote: remote.clone(),
        local: local.to_string_lossy().into_owned(),
        run_as,
    };
    let result = request_control(control, &pull).await?;
    let _ = exec_control(
        control,
        device,
        run_as,
        "/system/bin/rm",
        vec!["-f".into(), remote],
    )
    .await;
    match result {
        ControlResponse::Ok { message } => {
            println!("{message}: {}", local.display());
            Ok(())
        }
        ControlResponse::Error { message } => bail!(message),
        _ => bail!("unexpected server response"),
    }
}

pub(super) async fn run_packages(
    control: &str,
    device: Option<String>,
    run_as: RunAs,
    filter: Option<String>,
) -> Result<()> {
    let mut args = vec!["list".into(), "packages".into()];
    if let Some(filter) = filter {
        args.push(filter);
    }
    run_exec_checked(control, device, run_as, "/system/bin/pm", args).await
}

async fn clipboard_get(control: &str, device: Option<String>) -> Result<String> {
    match request_control(control, &ControlRequest::ClipboardGet { device }).await? {
        ControlResponse::Clipboard { text } => Ok(text),
        ControlResponse::Error { message } => bail!(message),
        _ => bail!("unexpected clipboard response"),
    }
}

async fn clipboard_set(control: &str, device: Option<String>, text: String) -> Result<()> {
    match request_control(control, &ControlRequest::ClipboardSet { device, text }).await? {
        ControlResponse::Ok { .. } => Ok(()),
        ControlResponse::Error { message } => bail!(message),
        _ => bail!("unexpected clipboard response"),
    }
}

pub(super) async fn run_clipboard(
    control: &str,
    device: Option<String>,
    command: ClipboardCommand,
) -> Result<()> {
    match command {
        ClipboardCommand::Get => {
            let text = clipboard_get(control, device).await?;
            print!("{text}");
            io::stdout().flush()?;
            Ok(())
        }
        ClipboardCommand::Set { text } => clipboard_set(control, device, text).await,
        ClipboardCommand::Clear => {
            match request_control(control, &ControlRequest::ClipboardClear { device }).await? {
                ControlResponse::Ok { .. } => Ok(()),
                ControlResponse::Error { message } => bail!(message),
                _ => bail!("unexpected clipboard response"),
            }
        }
    }
}

pub(super) async fn run_app(
    control: &str,
    device: Option<String>,
    run_as: RunAs,
    command: AppCommand,
) -> Result<()> {
    match command {
        AppCommand::Start { package } => {
            run_exec_checked(
                control,
                device,
                run_as,
                "/system/bin/monkey",
                vec![
                    "-p".into(),
                    package,
                    "-c".into(),
                    "android.intent.category.LAUNCHER".into(),
                    "1".into(),
                ],
            )
            .await
        }
        AppCommand::Stop { package } => {
            run_exec_checked(
                control,
                device,
                run_as,
                "/system/bin/am",
                vec!["force-stop".into(), package],
            )
            .await
        }
        AppCommand::Clear { package } => {
            run_exec_checked(
                control,
                device,
                run_as,
                "/system/bin/pm",
                vec!["clear".into(), package],
            )
            .await
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::{select_device, selector_matches};
    use crate::server::DeviceInfo;

    #[tokio::test]
    async fn accepts_legacy_final_reply_and_reports_errors_after_progress() {
        let meter = progress::Meter::default();
        let mut file = meter.start();
        let reply = b"{\"status\":\"ok\",\"message\":\"pushed 5 bytes\"}\n";
        assert!(matches!(
            read_response(&reply[..], Some(&mut file)).await.unwrap(),
            ControlResponse::Ok { .. }
        ));
        let reply = b"{\"status\":\"progress\",\"bytes\":3,\"total\":5}\n{\"status\":\"error\",\"message\":\"disk full\"}\n";
        assert!(
            matches!(read_response(&reply[..], Some(&mut file)).await.unwrap(), ControlResponse::Error { message } if message == "disk full")
        );
    }

    fn device(id: &str, name: &str) -> DeviceInfo {
        DeviceInfo {
            id: id.into(),
            name: name.into(),
            peer: "127.0.0.1:1".into(),
            mode: "outbound".into(),
            security: "secure".into(),
            protocol: "1.0".into(),
            capabilities: sidewire_protocol::capabilities::ALL,
        }
    }

    #[test]
    fn id_prefix_selects_between_duplicate_names() {
        let devices = vec![
            device("11111111111111111111111111111111", "twin"),
            device("22222222222222222222222222222222", "twin"),
        ];
        assert!(select_device(&devices, Some("twin")).is_err());
        assert_eq!(
            select_device(&devices, Some("11111111")).unwrap().id,
            devices[0].id
        );
        assert!(selector_matches(&devices[1], "2222"));
    }

    async fn check_install(allow_test: bool, response: ControlResponse, expect_hint: bool) {
        let id = rand::random::<u64>();
        let apk = std::env::temp_dir().join(format!("sidewire test {id:016x}.apk"));
        std::fs::write(&apk, b"mock APK").unwrap();
        let canonical = std::fs::canonicalize(&apk).unwrap();
        #[cfg(windows)]
        let endpoint = format!(r"\\.\pipe\sidewire-test-{id:016x}");
        #[cfg(unix)]
        let endpoint = format!("/tmp/sidewire-test-{id:016x}.sock");
        let expect_success = matches!(&response, ControlResponse::Exec { code: Some(0), .. });
        let server = async {
            #[cfg(windows)]
            let mut pipe = tokio::net::windows::named_pipe::ServerOptions::new()
                .first_pipe_instance(true)
                .create(&endpoint)
                .unwrap();
            #[cfg(unix)]
            let listener = tokio::net::UnixListener::bind(&endpoint).unwrap();
            let mut requests = Vec::new();
            for response in [
                ControlResponse::Ok {
                    message: "pushed mock APK".into(),
                },
                response,
                ControlResponse::Exec {
                    stdout: String::new(),
                    stderr: String::new(),
                    code: Some(0),
                },
            ] {
                #[cfg(windows)]
                let stream = {
                    pipe.connect().await.unwrap();
                    let connected = pipe;
                    pipe = tokio::net::windows::named_pipe::ServerOptions::new()
                        .create(&endpoint)
                        .unwrap();
                    connected
                };
                #[cfg(unix)]
                let stream = listener.accept().await.unwrap().0;
                let mut reader = BufReader::new(stream);
                let mut line = String::new();
                reader.read_line(&mut line).await.unwrap();
                requests.push(serde_json::from_str::<ControlRequest>(&line).unwrap());
                let mut encoded = serde_json::to_vec(&response).unwrap();
                encoded.push(b'\n');
                reader.get_mut().write_all(&encoded).await.unwrap();
                reader.get_mut().flush().await.unwrap();
            }
            requests
        };
        let result = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            tokio::join!(
                server,
                run_install(
                    &endpoint,
                    Some("test-device".into()),
                    RunAs::Root,
                    allow_test,
                    apk.clone(),
                    true,
                )
            )
        })
        .await;
        std::fs::remove_file(apk).unwrap();
        #[cfg(unix)]
        std::fs::remove_file(endpoint).unwrap();
        let (requests, install) = result.expect("mock install timed out");
        assert_eq!(install.is_ok(), expect_success);
        if let Err(error) = install {
            assert_eq!(
                error.to_string().contains("sidewire install -t"),
                expect_hint
            );
        }
        let ControlRequest::Push { local, remote, .. } = &requests[0] else {
            panic!("expected APK push");
        };
        assert_eq!(local, &canonical.to_string_lossy());
        assert!(remote.starts_with("/data/local/tmp/sidewire-install-"));
        let ControlRequest::Exec { program, args, .. } = &requests[1] else {
            panic!("expected package manager install");
        };
        assert_eq!(program, "/system/bin/pm");
        let mut expected = vec!["install", "-r"];
        if allow_test {
            expected.push("-t");
        }
        expected.push(remote);
        assert_eq!(args, &expected);
        let ControlRequest::Exec { program, args, .. } = &requests[2] else {
            panic!("expected temporary APK cleanup");
        };
        assert_eq!(program, "/system/bin/rm");
        assert_eq!(args, &["-f", remote]);
        for request in requests {
            let (ControlRequest::Push { device, run_as, .. }
            | ControlRequest::Exec { device, run_as, .. }) = request
            else {
                panic!("unexpected install request");
            };
            assert_eq!(device.as_deref(), Some("test-device"));
            assert!(matches!(run_as, RunAs::Root));
        }
    }

    #[tokio::test]
    async fn install_forwards_flags_and_cleans_up_on_success_and_failure() {
        for allow_test in [false, true] {
            for (stdout, stderr, code) in [
                ("Success", "", Some(0)),
                ("Failure [INSTALL_FAILED_TEST_ONLY]", "", Some(1)),
                ("", "Failure [INSTALL_FAILED_TEST_ONLY]", Some(1)),
                ("Failure [INSTALL_FAILED_VERSION_DOWNGRADE]", "", Some(1)),
                ("", "terminated", None),
            ] {
                let expect_hint = !allow_test
                    && (stdout.contains("INSTALL_FAILED_TEST_ONLY")
                        || stderr.contains("INSTALL_FAILED_TEST_ONLY"));
                check_install(
                    allow_test,
                    ControlResponse::Exec {
                        stdout: stdout.into(),
                        stderr: stderr.into(),
                        code,
                    },
                    expect_hint,
                )
                .await;
            }
        }
        check_install(
            true,
            ControlResponse::Error {
                message: "device disconnected".into(),
            },
            false,
        )
        .await;
    }
}
