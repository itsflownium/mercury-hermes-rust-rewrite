pub use mercury_gateway_core::owner::{
    OwnerConnection, ScopedSessionTicket, default_dir, discover, dispatch_role, ensure_configured,
    ensure_local, profile_id,
};

#[cfg(any(feature = "openai-server", test))]
fn take_openai_server(
    args: &mut std::iter::Peekable<impl Iterator<Item = String>>,
) -> anyhow::Result<bool> {
    if args.next_if_eq("--openai-server").is_none() {
        return Ok(false);
    }
    anyhow::ensure!(
        args.peek().is_none_or(|arg| arg.starts_with('-')),
        "Use a single profile listener"
    );
    Ok(true)
}

#[test]
fn openai_server_selects_only_a_single_profile_and_preserves_listener_options() {
    let mut plain = ["--port", "0"].map(str::to_owned).into_iter().peekable();
    assert!(!take_openai_server(&mut plain).unwrap());
    assert_eq!(plain.collect::<Vec<_>>(), ["--port", "0"]);

    let mut selected = ["--openai-server", "--port", "0"]
        .map(str::to_owned)
        .into_iter()
        .peekable();
    assert!(take_openai_server(&mut selected).unwrap());
    assert_eq!(selected.collect::<Vec<_>>(), ["--port", "0"]);

    let mut host = ["--openai-server", "host"]
        .map(str::to_owned)
        .into_iter()
        .peekable();
    assert_eq!(
        take_openai_server(&mut host).unwrap_err().to_string(),
        "Use a single profile listener"
    );
}

#[cfg(feature = "openai-server")]
#[tokio::test]
async fn openai_server_routes_the_version_flag_without_opening_a_listener() {
    serve(["--openai-server", "--version"].map(str::to_owned))
        .await
        .unwrap();
}

pub async fn serve(args: impl IntoIterator<Item = String>) -> anyhow::Result<()> {
    super::register_model_providers()?;
    #[cfg(feature = "openai-server")]
    let mut args = args.into_iter().peekable();
    #[cfg(feature = "openai-server")]
    if take_openai_server(&mut args)? {
        return mercury_gateway_core::owner::serve(args, |config| {
            super::configure_stock_plugins(config);
            config.inbound_adapter = Some(mercury_openai_plugin::adapter());
        })
        .await;
    }
    #[cfg(feature = "timeline")]
    let args = {
        let args: Vec<_> = args.into_iter().collect();
        if super::timeline::handle(&args, |line| println!("{line}")).await? {
            return Ok(());
        }
        args
    };
    mercury_gateway_core::owner::serve(args, super::configure_stock_plugins).await
}

/// Write an operator failure to stderr, leaving other errors to the launcher.
pub fn report_operator_error(error: &anyhow::Error) -> bool {
    let Some(report) = mercury_gateway_core::owner::operator_error_json(error) else {
        return false;
    };
    eprintln!("{report}");
    true
}
