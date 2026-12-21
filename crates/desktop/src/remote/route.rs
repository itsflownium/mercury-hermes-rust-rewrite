//! Local and remote routing, profile scope and identity of cached gateway views.
use super::*;

#[derive(Clone, PartialEq, Eq, Hash)]
pub(in super::super) enum Route {
    Local,
    Remote {
        origin: String,
        /// The authenticated dashboard URL for a stock gateway.
        stock_base: Option<String>,
        /// The profile a host-scoped stock socket addresses, carried as the `profile` parameter.
        /// The dashboard authorizes the whole host, while a `/p/<name>` mount is a cookie-only
        /// page a bearer client cannot open (it answers 302 to /auth/login).
        profile: Option<String>,
        token: String,
        binding: String,
        tls_ca: Option<PathBuf>,
        tls_pin: Option<Vec<u8>>,
    },
}

fn tls_ca(value: &str) -> Option<PathBuf> {
    (!value.trim().is_empty()).then(|| PathBuf::from(value.trim()))
}

#[derive(Clone, serde::Deserialize)]
pub(in super::super) struct StockProfile {
    pub name: String,
    pub model: Option<String>,
}

/// A profile name is any single decoder-safe segment. The name travels as an RPC parameter, not a
/// URL path, so the only names refused are ones that are empty, longer than the gateway accepts, or
/// could address another directory (a separator, `.`/`..`, a control character). No cap on how
/// many profiles a host serves, and no assumed naming scheme.
pub(super) fn valid_stock_profile(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && !matches!(name, "." | "..")
        && name.trim() == name
        && !name.contains(['/', '\\'])
        && !name.chars().any(char::is_control)
}

impl Route {
    pub fn remote(root: &Path, origin: &str, ca: &str) -> Result<Self, String> {
        let origin = origin.trim().trim_end_matches('/').to_owned();
        if origin.is_empty() {
            return Err(tr("Select a gateway URL before opening a chat.").into());
        }
        let token = connections::saved_token(root, &origin)?;
        let (binding, stock) = if token.is_empty() {
            crate::gateway_oauth::view_identity(root, &origin)?
        } else {
            (token_binding(&token), false)
        };
        let tls_ca = tls_ca(ca);
        let tls_pin = tls_ca
            .is_none()
            .then(|| crate::tls_trust::pin(root, &origin))
            .flatten();
        let stock_base = stock.then(|| origin.clone());
        Ok(Self::Remote {
            origin,
            stock_base,
            profile: None,
            token,
            binding,
            tls_ca,
            tls_pin,
        })
    }
    pub fn auth_origin(&self) -> Option<&str> {
        match self {
            Self::Remote {
                origin, stock_base, ..
            } => Some(stock_base.as_deref().unwrap_or(origin)),
            Self::Local => None,
        }
    }
    pub fn is_stock(&self) -> bool {
        matches!(
            self,
            Self::Remote {
                stock_base: Some(_),
                ..
            }
        )
    }
    /// The profile this route addresses on a host-scoped stock socket, when it names one.
    pub fn profile(&self) -> Option<&str> {
        match self {
            Self::Remote { profile, .. } => profile.as_deref(),
            Self::Local => None,
        }
    }
    /// The profile a host-scoped stock socket addresses, when the route names one.
    pub fn stock_profile(&self) -> Option<&str> {
        match self {
            Self::Remote { profile, .. } => profile.as_deref(),
            Self::Local => None,
        }
    }
    pub(in super::super) fn for_stock_profile(mut self, profile: &str) -> Result<Self, String> {
        if let Self::Remote {
            stock_base: Some(_),
            profile: slot,
            ..
        } = &mut self
        {
            if !valid_stock_profile(profile) {
                return Err(tr("Invalid gateway profile name.").into());
            }
            // One root socket addresses every profile the host serves; only the parameter says
            // which, so the connection, its sign-in and its TLS pin stay the root's.
            *slot = (profile != "default").then(|| profile.to_owned());
        }
        Ok(self)
    }
    pub fn selected(root: &Path, state: &connections::State) -> Result<Self, String> {
        match state.config.mode {
            connections::Mode::Local => Ok(Self::Local),
            connections::Mode::Ssh => {
                let tunnel = state
                    .tunnel
                    .as_ref()
                    .ok_or(tr("Connect the selected SSH tunnel before opening a chat."))?;
                let pin = tls_ca(&state.config.tls_ca)
                    .is_none()
                    .then(|| crate::tls_trust::pin(root, &tunnel.url))
                    .flatten();
                Ok(Self::Remote {
                    origin: tunnel.url.clone(),
                    stock_base: None,
                    profile: None,
                    token: tunnel.token.clone(),
                    binding: token_binding(&tunnel.token),
                    tls_ca: tls_ca(&state.config.tls_ca),
                    tls_pin: pin,
                })
            }
            connections::Mode::Remote | connections::Mode::Cloud => {
                Self::remote(root, &state.config.url, &state.config.tls_ca)?
                    .for_stock_profile(state.stock_profile())
            }
        }
    }
}

fn token_binding(token: &str) -> String {
    use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
    URL_SAFE_NO_PAD.encode(ring::digest::digest(&ring::digest::SHA256, token.as_bytes()).as_ref())
}

impl Route {
    pub fn view_key(&self) -> Option<String> {
        match self {
            Self::Remote {
                origin,
                binding,
                profile: Some(profile),
                ..
            } => Some(format!(
                "{}:{}:{}:{}",
                origin.len(),
                origin,
                binding,
                profile
            )),
            // A route without a named profile keeps the key it has always had: `gateway-views`
            // directories and their saved `last-general-session` must survive the update.
            Self::Remote {
                origin,
                binding,
                profile: None,
                ..
            } => Some(format!("{}:{}:{}", origin.len(), origin, binding)),
            Self::Local => None,
        }
    }

    /// The key an unsolicited, route-scoped event is addressed by. The local gateway has no view
    /// key, so its events all carry one name.
    pub fn event_key(&self) -> String {
        self.view_key().unwrap_or_else(|| "local".into())
    }
}
