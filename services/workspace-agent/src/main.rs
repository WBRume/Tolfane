use workspace_agent::Settings;
fn main() -> anyhow::Result<()> {
    #[cfg(target_os = "linux")]
    if std::env::args().nth(1).as_deref() == Some("views") {
        return workspace_agent::views();
    }
    #[cfg(target_os = "linux")]
    if std::env::args().nth(1).as_deref() == Some("isolate") {
        if let Err(e) = workspace_agent::isolate() {
            eprintln!("Isolation failed: {e}");
            std::process::exit(130)
        }
        return Ok(());
    }
    let settings = Settings::load()?;
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?
        .block_on(settings.serve())
}
