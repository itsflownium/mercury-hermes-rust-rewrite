use mercury_gateway_core::messaging::ConnectionFailure;

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum MailError {
    Auth,
    Tls,
    Network,
    Protocol,
    ServerTemp,
    Cancelled,
}

impl MailError {
    pub(crate) fn status_message(&self, service: &str) -> String {
        match self {
            Self::Auth => format!(
                "{service} authentication failed: account authorization was rejected or expired; re-enroll the mailbox credential"
            ),
            Self::Tls => format!("{service} TLS verification failed"),
            Self::Network => format!("{service} connection failed"),
            Self::Protocol => format!("{service} protocol error"),
            Self::ServerTemp => format!("{service} temporary server refusal"),
            Self::Cancelled => format!("{service} operation cancelled"),
        }
    }

    pub(crate) fn connection_failure(&self) -> ConnectionFailure {
        match self {
            Self::Auth => ConnectionFailure::Credentials,
            Self::Tls | Self::Protocol => ConnectionFailure::Configuration,
            Self::Network | Self::ServerTemp => ConnectionFailure::Retryable,
            Self::Cancelled => ConnectionFailure::Stopped,
        }
    }
}

impl std::fmt::Display for MailError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.status_message("Mail"))
    }
}

impl std::error::Error for MailError {}

impl From<anyhow::Error> for MailError {
    fn from(_: anyhow::Error) -> Self {
        Self::Network
    }
}
