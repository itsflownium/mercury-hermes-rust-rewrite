use super::*;

/// GET {url}/api/status with the saved session token (fetchConnectionStatus).
pub(super) async fn test_remote(
    url: String,
    token: String,
    tls_ca: String,
) -> Result<String, String> {
    let base = url.trim().trim_end_matches('/').to_owned();
    if base.is_empty() {
        return Err(tr("Enter a remote URL first.").into());
    }
    let parsed = reqwest::Url::parse(&base).map_err(|_| tr("That URL is not valid.").to_owned())?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(tr("Use an https:// URL.").into());
    }
    let loopback = parsed
        .host_str()
        .is_some_and(|host| matches!(host, "localhost" | "127.0.0.1" | "[::1]"));
    if parsed.scheme() == "http" && !loopback {
        return Err(tr("Use an https:// URL for a remote gateway.").into());
    }
    let mut builder = reqwest::Client::builder().timeout(std::time::Duration::from_secs(8));
    if !tls_ca.trim().is_empty() {
        let pem = std::fs::read(tls_ca.trim()).map_err(|e| {
            crate::tr_format!(
                "Could not read the CA certificate: {e}",
                "无法读取 CA 证书：{e}",
                "無法讀取 CA 憑證：{e}"
            )
        })?;
        for cert in reqwest::Certificate::from_pem_bundle(&pem)
            .map_err(|_| tr("Could not parse the CA certificate").to_owned())?
        {
            builder = builder.add_root_certificate(cert);
        }
    }
    let client = builder.build().map_err(|e| e.to_string())?;
    let mut request = client.get(format!("{base}/api/status"));
    if !token.trim().is_empty() {
        request = request.bearer_auth(token.trim());
    }
    let response = request.send().await.map_err(|e| {
        if e.is_timeout() {
            tr("The gateway did not answer within 8 seconds.").to_owned()
        } else {
            tr("Could not reach that gateway.").to_owned()
        }
    })?;
    match response.status().as_u16() {
        401 | 403 => {
            return Err(tr(
                "The gateway refused this token. Sign in again or paste a new session token.",
            )
            .into());
        }
        s if s >= 400 => {
            return Err(crate::tr_format!(
                "The gateway answered HTTP {s}.",
                "网关返回 HTTP {s}。",
                "閘道返回 HTTP {s}。"
            ));
        }
        _ => {}
    }
    let body: serde_json::Value = response.json().await.unwrap_or_default();
    let version = body["version"]
        .as_str()
        .or_else(|| body["hermes_version"].as_str())
        .unwrap_or_default();
    Ok(crate::tr_format!(
        "Connected to {base}{}",
        "已连接到 {base}{}",
        "已連線到 {base}{}",
        if version.is_empty() {
            String::new()
        } else {
            format!(" · {version}")
        }
    ))
}

pub(super) fn provider_set_body(form: &ProviderForm) -> serde_json::Value {
    let mut body = serde_json::json!({
        "base_url": form.base_url.trim(),
        "model": form.model.trim(),
        "kind": form.kind,
    });
    if form.kind.uses_catalog_route() {
        if let Some(protocol) = form.protocol.as_deref() {
            body["protocol"] = serde_json::json!(protocol);
        }
        if let Some(api_base_url) = form.api_base_url.as_deref() {
            body["api_base_url"] = serde_json::json!(api_base_url);
        }
        if let Some(reasoning_field) = form.reasoning_field.as_deref() {
            body["reasoning_field"] = serde_json::json!(reasoning_field);
        }
        if !form.reasoning_efforts.is_empty() {
            body["reasoning_efforts"] = serde_json::json!(form.reasoning_efforts);
        }
        if form.kind.is_commandcode() {
            body["zdr"] = serde_json::json!(form.zdr);
        }
    }
    if !form.api_key.trim().is_empty() {
        body["api_key"] = serde_json::json!(form.api_key.trim());
    }
    body
}

pub(super) fn provider_status(form: &mut ProviderForm, value: &serde_json::Value, note: &str) {
    form.base_url = value["base_url"].as_str().unwrap_or_default().to_owned();
    form.model = value["model"].as_str().unwrap_or_default().to_owned();
    form.kind = serde_json::from_value(value["kind"].clone()).unwrap_or_default();
    form.protocol = value["protocol"].as_str().map(str::to_owned);
    form.api_base_url = value["api_base_url"].as_str().map(str::to_owned);
    form.reasoning_field = value["reasoning_field"].as_str().map(str::to_owned);
    form.reasoning_efforts = value["reasoning_efforts"]
        .as_array()
        .map(|efforts| {
            efforts
                .iter()
                .filter_map(serde_json::Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    // ZDR defaults on for a new endpoint; take the gateway's reported value when present.
    form.zdr = value["zdr"].as_bool().unwrap_or(true);
    form.has_key = value["has_key"].as_bool().unwrap_or(false);
    form.source = value["source"].as_str().unwrap_or_default().to_owned();
    form.api_key.clear();
    form.result = Some(Ok(note.to_owned()));
}

pub(super) fn probe_script(ssh: &Ssh) -> String {
    format!(
        "uname -sm; {} --version 2>&1 | head -1",
        super::super::ssh_tunnel::agent_command(ssh)
    )
}

/// ssh into the host and look for the agent, like the desktop's SSH probe.
pub(super) fn test_ssh(ssh: Ssh) -> Result<String, String> {
    let host = ssh.host.trim();
    if host.is_empty() {
        return Err(tr("Enter an SSH host before connecting.").into());
    }
    if host.starts_with('-') || ssh.user.starts_with('-') {
        return Err(tr("That host is not valid.").into());
    }
    let target = if ssh.user.trim().is_empty() {
        host.to_owned()
    } else {
        format!("{}@{host}", ssh.user.trim())
    };

    let mut command = std::process::Command::new("ssh");
    command.args([
        "-o",
        "BatchMode=yes",
        "-o",
        "ConnectTimeout=8",
        "-o",
        "StrictHostKeyChecking=accept-new",
    ]);
    if !ssh.port.trim().is_empty() {
        command.args(["-p", ssh.port.trim()]);
    }
    if !ssh.key.trim().is_empty() {
        command.args(["-i", ssh.key.trim()]);
    }
    command.arg("--").arg(&target).arg(probe_script(&ssh));
    let output = command
        .output()
        .map_err(|_| "ssh is not available on this computer.".to_owned())?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    if !output.status.success() && stdout.trim().is_empty() {
        let stderr = String::from_utf8_lossy(&output.stderr).to_lowercase();
        return Err(if stderr.contains("timed out") {
            tr("SSH connection timed out. The host may be unreachable or asleep.").into()
        } else if stderr.contains("permission denied") {
            tr("The host refused this key. Check the user and identity file.").into()
        } else {
            tr("Could not reach that host over SSH. Check the host, port, and your network.").into()
        });
    }
    let mut lines = stdout.lines();
    let platform = lines.next().unwrap_or("unknown").trim().to_owned();
    let version = lines.next().unwrap_or_default().trim();
    if version.is_empty() || version.contains("not found") || version.contains("No such file") {
        return Err(crate::tr_format!(
            "Reachable: {host} ({platform}), but the remote agent was not found. Set the agent path.",
            "可连接到 {host}（{platform}），但找不到远程智能体。请设置智能体路径。",
            "可連線到 {host}（{platform}），但找不到遠端代理程式。請設定代理程式路徑。"
        ));
    }
    Ok(crate::tr_format!(
        "Reachable: {host} ({platform}) — Agent found · {version}",
        "可连接到 {host}（{platform}）· 已找到智能体 · {version}",
        "可連線到 {host}（{platform}）· 已找到代理程式 · {version}"
    ))
}
