//! Stock HTTP routes share the native run access and idempotency checks.
use super::*;

/// An adapter failure keeps the gateway's complete HTTP response, including
/// headers and status, off the success path of each receipt operation.
#[derive(Debug)]
pub struct RunError(Box<Response>);

impl From<Response> for RunError {
    fn from(response: Response) -> Self {
        Self(Box::new(response))
    }
}

impl IntoResponse for RunError {
    fn into_response(self) -> Response {
        *self.0
    }
}

/// A stock HTTP adapter receives this capability only after the same
/// authentication, profile check and key validation as the native run API.
/// It cannot select an endpoint, access provider credentials or settle a tool.
#[derive(Clone)]
pub struct RunClient {
    shared: Arc<Shared>,
    access: Arc<auth::Access>,
    locks: keys::Locks,
    key: Option<String>,
}

/// Opaque handle to one owner-backed receipt. A dropped stream drops only
/// the observer. The owner remains responsible for the turn and its effects.
#[derive(Clone)]
pub struct RunTicket {
    client: RunClient,
    run: Run,
    replayed: bool,
}

async fn authorize_adapter(
    RunAccess(access): RunAccess,
    State(shared): State<Arc<Shared>>,
    axum::Extension(locks): axum::Extension<keys::Locks>,
    mut request: axum::extract::Request,
    next: axum::middleware::Next,
) -> Result<Response, RunError> {
    let q = query(Query::<ProfileQuery>::try_from_uri(request.uri()))?;
    check_profile(&shared, q.profile.as_deref())?;
    let key = keys::key(request.headers(), &access, "run-adapter")?;
    request.extensions_mut().insert(RunClient {
        shared,
        access: Arc::new(access),
        locks,
        key,
    });
    let mut response = next.run(request).await;
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("no-store, no-transform"),
    );
    Ok(response)
}

pub(super) fn routes(shared: &Arc<Shared>) -> Router<Arc<Shared>> {
    let Some(plugin) = shared.run_adapter else {
        return Router::new();
    };
    (plugin.routes)()
        .route_layer(axum::middleware::from_fn_with_state(
            shared.clone(),
            authorize_adapter,
        ))
        .layer(axum::Extension(keys::Locks::default()))
        .with_state(())
}

impl RunClient {
    fn active(&self) -> Result<(), RunError> {
        if self.access.inactive() {
            return Err(failure(
                StatusCode::UNAUTHORIZED,
                4403,
                "unauthenticated",
                "Access expired",
            )
            .into());
        }
        Ok(())
    }

    fn failure(&self, error: RpcError) -> RunError {
        result(Err(error), StatusCode::OK, &self.access).into()
    }

    pub async fn model(&self) -> Result<String, RunError> {
        self.active()?;
        let shared = self.shared.clone();
        let model = tokio::task::spawn_blocking(move || shared.profile_model().config.model)
            .await
            .map_err(|_| {
                failure(
                    StatusCode::SERVICE_UNAVAILABLE,
                    -32603,
                    "model_unavailable",
                    "Could not read the selected model",
                )
            })?;
        self.active()?;
        Ok(model)
    }

    pub async fn lookup(&self, protocol: &'static str, id: &str) -> Result<RunTicket, RunError> {
        self.active()?;
        let run = Run::lookup(&self.shared, &self.access, id)
            .await
            .map_err(|e| self.failure(e))?;
        run.check_adapter(&self.shared, protocol)
            .await
            .map_err(|e| self.failure(e))?;
        Ok(RunTicket {
            client: self.clone(),
            run,
            replayed: false,
        })
    }

    /// The protocol and model participate in idempotency. Delivery choices
    /// such as SSE versus JSON do not change the admitted operation.
    pub async fn submit(
        &self,
        protocol: &'static str,
        prompt: String,
        model: Option<String>,
        session: Option<String>,
        previous: Option<String>,
    ) -> Result<RunTicket, RunError> {
        self.active()?;
        let previous = match previous {
            Some(id) => Some(self.lookup(protocol, &id).await?.run),
            None => None,
        };
        let input =
            run_projection::RunInput::for_adapter(protocol, prompt, model, session, previous)
                .map_err(|e| self.failure(e))?;
        let client = self.clone();
        let (run, replayed) = tokio::spawn(async move {
            client.active()?;
            public::start(
                &client.shared,
                &client.access,
                &client.locks,
                client.key.clone(),
                input,
            )
            .await
            .map_err(|e| client.failure(e))
        })
        .await
        .map_err(|_| {
            failure(
                StatusCode::INTERNAL_SERVER_ERROR,
                -32603,
                "internal_error",
                "Run submission interrupted",
            )
        })??;
        self.active()?;
        Ok(RunTicket {
            client: self.clone(),
            run,
            replayed,
        })
    }
}

impl RunTicket {
    pub fn id(&self) -> String {
        self.run.id(&self.client.shared)
    }

    pub fn session_id(&self) -> &str {
        &self.run.session
    }

    pub fn replayed(&self) -> bool {
        self.replayed
    }

    pub async fn cancel(&self) -> Result<(), RunError> {
        self.client.active()?;
        self.run
            .cancel(&self.client.shared, &self.client.access)
            .await
            .map_err(|e| self.client.failure(e))?;
        self.client.active()
    }

    /// Expose a bounded projection. Never export tool arguments, tool
    /// output, approval commands or the session's earlier transcript.
    pub async fn snapshot(&self, after: u64, epoch: Option<&str>) -> Result<Value, RunError> {
        self.client.active()?;
        let shared = &self.client.shared;
        let state = self
            .run
            .adapter_snapshot(shared, after, epoch)
            .await
            .map_err(|e| self.client.failure(e))?;
        self.client.active()?;
        let prompt = &state["open_requests"][0];
        let pending = prompt["request_id"].as_str().map(|id| json!({
            "request_id":id,"kind":prompt["kind"],"execution_generation":prompt["execution_generation"],
            "expires_ms":prompt["expires_ms"]
        }));
        Ok(json!({
            "status":public::status(&state),"model":state["model"],"created":state["created"],
            "settled":state["receipt"]["status"] == "terminal","tools":state["tools"],"pending":pending,"text":state["receipt"]["result"]["text"],
            "delta":state["delta"],"epoch":state["epoch"],"sequence":state["sequence"],
            "gap":state["gap"]
        }))
    }
}
