//! Access the connection and route attached to this view.
use super::*;

impl View {
    pub fn is_remote(&self) -> bool {
        matches!(
            self.connection.as_ref().map(|c| &c.route),
            Some(remote::Route::Remote { .. })
        )
    }
    pub fn route_key(&self) -> Option<String> {
        self.connection.as_ref()?.route.view_key()
    }
    /// The key an unsolicited, route-scoped gateway event carries. Without a connection there is
    /// no gateway to hear from; the local profile's key names its own list.
    pub fn route_event_key(&self) -> String {
        self.connection
            .as_ref()
            .map(|connection| connection.route.event_key())
            .unwrap_or_else(|| "local".into())
    }
    pub(in super::super) fn connection(&self) -> Option<Arc<remote::Connection>> {
        self.connection.clone()
    }
    /// The session this window has attached; a surface outside this module addresses it by id.
    pub(in super::super) fn session_id(&self) -> Option<&str> {
        self.sid.as_deref()
    }
    pub(in super::super) fn connected(&self) -> bool {
        self.connection
            .as_ref()
            .is_some_and(|connection| connection.is_open())
    }
    pub fn remote_not_ready(&self) -> bool {
        !self.ready && self.is_remote()
    }
}
impl View {
    pub fn backend_route(&self) -> Option<&remote::Route> {
        self.connection.as_ref().map(|conn| &conn.route)
    }
}
