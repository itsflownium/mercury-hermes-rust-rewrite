use super::*;

pub(in super::super) async fn landing(
    State(shared): State<Arc<Shared>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Response {
    let auth = &shared.auth;
    let published = match auth.publication(shared.address, &headers, peer) {
        Ok(published) => published,
        Err(response) => return response,
    };
    match auth.authorize(&shared.token, shared.address, &headers, peer) {
        Ok(access) => {
            let nonce = secret();
            let scope = auth
                .inbox_owner_scope(&access, &headers, &shared.profile_id)
                .unwrap_or_default();
            let html = include_str!("workspace.html")
                .replace("__NONCE__", &nonce)
                .replace("__INBOX_SCOPE__", &scope);
            ([(header::CACHE_CONTROL, "no-store"),
                (header::REFERRER_POLICY, "no-referrer"),
                (header::CONTENT_SECURITY_POLICY, &format!("default-src 'none'; connect-src 'self'; style-src 'nonce-{nonce}'; script-src 'nonce-{nonce}'; frame-ancestors 'none'; base-uri 'none'; form-action 'self'"))],
                Html(html)).into_response()
        }
        Err(_) if auth.password.is_some() || auth.oauth.configured() => {
            Redirect::to(&format!("{}/login", published.prefix)).into_response()
        }
        Err(response) => response,
    }
}

pub(in super::super) async fn providers(
    State(shared): State<Arc<Shared>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Response {
    if let Err(status) = shared.auth.audience(shared.address, &headers, peer) {
        return status.into_response();
    }
    let mut providers = Vec::new();
    if shared.auth.password.is_some() {
        providers.push(
            json!({"name":"basic","display_name":"Username / Password","supports_password":true}),
        );
    }
    if shared.auth.oauth.configured() {
        providers.push(json!({"name":"google","display_name":"Google via Mercury Desktop","supports_password":false}));
    }
    if providers.is_empty() && shared.auth.deployment_token.is_none() {
        return error(
            StatusCode::SERVICE_UNAVAILABLE,
            "no auth providers registered",
        );
    }
    protected(json!({"providers":providers}))
}

pub(super) fn cookie(
    response: &mut Response,
    published: &Published,
    key: &str,
    value: &str,
    age: u64,
) {
    let path = if published.prefix.is_empty() {
        "/"
    } else {
        &published.prefix
    };
    let value =
        format!("{key}={value}; Path={path}; Max-Age={age}; Secure; HttpOnly; SameSite=Lax");
    response.headers_mut().append(
        header::SET_COOKIE,
        HeaderValue::from_str(&value).expect("valid cookie"),
    );
}

pub(super) fn login_form(password: bool, desktop: bool) -> Response {
    let nonce = secret();
    let password_form = if password {
        r#"<form id="login"><label>Username <input name="username" autocomplete="username" required></label>
<label>Password <input name="password" type="password" autocomplete="current-password" required></label>
<button>Sign in</button><p role="alert" id="error"></p></form>"#
    } else {
        ""
    };
    let desktop_form = if desktop {
        r#"<section id="desktop">
<a id="open-desktop" hidden>Open Mercury Desktop</a>
<p id="desktop-status" role="status">Preparing Desktop sign-in…</p>
<button id="retry-desktop" type="button" hidden>Start a new Desktop sign-in</button>
</section>"#
    } else {
        ""
    };
    let html = format!(
        r#"<!doctype html><html lang="en"><meta charset="utf-8">
<title>Sign in to Mercury</title><h1>Sign in to Mercury</h1>
{desktop_form}{password_form}
<script nonce="{nonce}">
const form = document.getElementById('login');
form?.addEventListener('submit', async event => {{
  event.preventDefault();
  const data = Object.fromEntries(new FormData(form));
  data.provider = 'basic';
  data.next = new URLSearchParams(location.search).get('next') || '';
  const output = document.getElementById('error');
  try {{
    const res = await fetch('auth/password-login', {{method:'POST', headers:{{'Content-Type':'application/json'}},
      body:JSON.stringify(data)}});
    const result = await res.json();
    if (!res.ok) throw new Error(result.detail || 'Sign-in failed');
    location.assign(result.next);
  }} catch (error) {{ output.textContent = error.message; }}
}});
const desktop = document.getElementById('desktop');
if (desktop) {{
  const link = document.getElementById('open-desktop');
  const status = document.getElementById('desktop-status');
  const retry = document.getElementById('retry-desktop');
  const requestJson = (path, data) => fetch('auth/mercury/handoff/' + path, {{
    method: 'POST', headers: {{'Content-Type':'application/json'}}, body: JSON.stringify(data)
  }});
  async function start() {{
    retry.hidden = true;
    link.hidden = true;
    status.textContent = 'Preparing Desktop sign-in…';
    try {{
      const response = await requestJson('start', {{}});
      if (!response.ok) throw new Error('Could not start Desktop sign-in.');
      const {{request, gateway}} = await response.json();
      const launch = new URL('mercury://gateway-sign-in');
      launch.searchParams.set('gateway', gateway);
      launch.searchParams.set('request', request);
      link.href = launch.href;
      link.hidden = false;
      status.textContent = 'Compare this code with the one shown in Desktop before approving: ' + request.slice(0, 8);
      const deadline = Date.now() + 300000;
      while (Date.now() < deadline) {{
        await new Promise(resolve => setTimeout(resolve, 2000));
        const redemption = await requestJson('redeem', {{request}});
        if (redemption.status === 202) continue;
        if (!redemption.ok) throw new Error('Desktop sign-in expired or was denied.');
        location.assign((await redemption.json()).next);
        return;
      }}
      throw new Error('Desktop sign-in expired.');
    }} catch (error) {{
      status.textContent = error.message;
      link.hidden = true;
      retry.hidden = false;
    }}
  }}
  retry.addEventListener('click', start);
  start();
}}
</script></html>"#
    );
    ([(header::CACHE_CONTROL, "no-store"),
        (header::REFERRER_POLICY, "no-referrer"),
        (header::CONTENT_SECURITY_POLICY, &format!("default-src 'none'; connect-src 'self'; script-src 'nonce-{nonce}'; frame-ancestors 'none'; base-uri 'none'; form-action 'self'"))],
        Html(html)).into_response()
}
