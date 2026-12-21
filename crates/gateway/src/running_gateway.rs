//! Public controls and shutdown for a running gateway.
use super::*;

impl RunningGateway {
    pub fn address(&self) -> SocketAddr {
        self.address
    }
    pub fn token(&self) -> &str {
        &self.shared.token
    }
    pub fn http_url(&self) -> String {
        format!(
            "{}://{}",
            if self.tls { "https" } else { "http" },
            self.address
        )
    }
    pub fn websocket_url(&self) -> String {
        format!(
            "{}://{}/api/ws",
            if self.tls { "wss" } else { "ws" },
            self.address
        )
    }
    pub async fn configure_adapter(&self, config: messaging::AdapterConfig) -> Result<()> {
        self.shared.messaging.configure(&self.shared, config).await
    }
    pub async fn set_adapter_policy(
        &self,
        name: &str,
        policy: messaging::AccessPolicy,
    ) -> Result<()> {
        self.shared.messaging.policy(name, policy).await
    }
    pub async fn stop_adapter(&self, name: &str) -> bool {
        self.shared.messaging.stop(name).await
    }
    pub async fn adapter_settings(&self) -> Result<Vec<messaging::ConnectionSettings>> {
        self.shared.messaging.settings().await
    }
    pub async fn begin_adapter_enrollment(
        &self,
        name: &str,
        ttl: Duration,
    ) -> Result<messaging::EnrollmentLease> {
        self.shared
            .messaging
            .begin_enrollment(name, ttl.as_millis().try_into()?)
            .await
    }
    pub async fn complete_adapter_enrollment(
        &self,
        name: &str,
        lease: &str,
        credential: messaging::EnrollmentCredential,
    ) -> Result<()> {
        self.shared
            .messaging
            .complete_enrollment(&self.shared, name, lease, credential)
            .await
    }
    pub async fn enable_adapter(&self, name: &str, enabled: bool) -> Result<()> {
        self.shared
            .messaging
            .enable(&self.shared, name, enabled)
            .await
    }
    pub async fn bind_adapter_receiver(
        &self,
        receiver: &str,
        names: &[String],
    ) -> Result<messaging::SharedReceiver> {
        self.shared
            .messaging
            .bind_receiver(self.shared.library.root(), receiver, names)
            .await
    }
    pub async fn messaging_status(&self) -> Result<Value> {
        self.shared.messaging.status(&self.shared.profile_id).await
    }
    pub async fn resolve_delivery(
        &self,
        connection: String,
        delivery: String,
        part: u32,
        attempt: u32,
        resolution: messaging::DeliveryResolution,
    ) -> Result<bool> {
        self.shared
            .messaging
            .resolve(connection, delivery, part, attempt, resolution)
            .await
    }
    pub async fn bind_messaging_conversation(
        &self,
        destination: &str,
        binding: &str,
    ) -> Result<()> {
        self.shared
            .messaging
            .bind_conversation(destination, binding)
            .await
    }
    pub async fn bind_messaging_provisioned_destination(
        &self,
        connection: &str,
        delivery: &str,
        part: u32,
        attempt: u32,
    ) -> Result<String> {
        self.shared
            .messaging
            .bind_provisioned_destination(
                self.shared.library.root(),
                connection,
                delivery,
                part,
                attempt,
            )
            .await
    }
    pub async fn set_messaging_wake_target(
        &self,
        connection: &str,
        target: messaging::WakeTarget,
    ) -> Result<()> {
        self.shared
            .messaging
            .set_wake_target(connection, target)
            .await
    }
    pub fn send_messaging_notification(
        &self,
        route: &str,
        request: &str,
        text: String,
    ) -> Result<String> {
        let _operation = self
            .shared
            .admit_operation()
            .map_err(|error| anyhow::Error::msg(error.message))?;
        self.shared
            .messaging
            .manual_notification(route, request, text)
    }
    /// Publish a committed native reply with its source and audience retained.
    pub fn publish_messaging_result(
        &self,
        source: &str,
        route: &str,
        request: &str,
    ) -> Result<String> {
        let _operation = self
            .shared
            .admit_operation()
            .map_err(|error| anyhow::Error::msg(error.message))?;
        self.shared
            .messaging
            .attributed_result(source, route, request)
    }
    pub async fn restore_messaging_route(&self, route: String) -> Result<bool> {
        self.shared.messaging.restore_route(route).await
    }
    /// Stop the gateway immediately and wait for its profile lock to be released.
    /// Fails when the profile was not released within the phase bound, so a
    /// caller never reads success while other clones still hold the lock.
    pub async fn shutdown(mut self) -> Result<()> {
        self.shared.stop_now();
        if let Some(mut task) = self.scheduler_task.take() {
            if let Err(error) = await_shutdown_task(
                "scheduler",
                "Scheduler task stopped unexpectedly",
                &mut task,
            )
            .await
            {
                eprintln!("gateway shutdown phase scheduler task failed: {error:#}");
            }
        }
        let listener_result = match self.task.take() {
            Some(mut task) => {
                match await_shutdown_task(
                    "listener",
                    "Gateway task stopped unexpectedly",
                    &mut task,
                )
                .await
                {
                    Ok(Some(result)) => result,
                    Ok(None) => Ok(()),
                    Err(error) => Err(error),
                }
            }
            None => Ok(()),
        };
        // On timeout the services task is aborted (see `stop_turns`):
        // futures drop at their await points, so processes a turn
        // itself spawned (shell capture, cron scripts) are killed on
        // drop. Plugin workers and MCP stdio servers are runtime-owned:
        // they survive a turn abort and die at plugins close or
        // process exit. Effects a turn already performed outside the
        // process are not undone.
        let services_result = match self.services_task.take() {
            Some(mut task) => {
                match await_shutdown_task(
                    "services",
                    "Profile services stopped unexpectedly",
                    &mut task,
                )
                .await
                {
                    Ok(_) => Ok(()),
                    Err(error) => Err(error),
                }
            }
            None => Ok(()),
        };
        // Closing HTTP connections can still hold the router state after the listener finishes.
        let profile_released = self.profile_released.clone();
        let shared_weak = Arc::downgrade(&self.shared);
        drop(self);
        let released = await_profile_released(&profile_released, || {
            shared_weak
                .upgrade()
                .map_or(0, |shared| Arc::strong_count(&shared).saturating_sub(1))
        })
        .await;
        let result = listener_result.and(services_result);
        match result {
            Err(error) => Err(error),
            Ok(()) if released => Ok(()),
            Ok(()) => Err(anyhow::anyhow!(
                "gateway profile was not released within {SHUTDOWN_PHASE_TIMEOUT:?}; \
                 other Shared clones still hold the profile lock"
            )),
        }
    }
}

impl Drop for RunningGateway {
    fn drop(&mut self) {
        self.shared.stop_now();
    }
}
