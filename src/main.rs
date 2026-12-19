mod app;
mod cache;
mod cli;
mod config;
mod diffgen;
mod format;
mod github;
mod inbox;
mod languages;
mod lsp;
mod model;
mod session;
mod shell_env;
mod store;
#[cfg(test)]
mod testing;
mod zed;

use clap::Parser as _;

fn main() {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("ogre=info")).init();
    let cli = cli::Cli::parse();
    let result = match cli.command {
        Some(command) => cli::run(command),
        None => {
            // SAFETY: nothing has started a thread yet.
            unsafe { shell_env::inherit() };
            launch(cli.pull.as_deref())
        }
    };
    if let Err(error) = result {
        eprintln!("error: {error:#}");
        std::process::exit(1);
    }
}

fn launch(pull: Option<&str>) -> anyhow::Result<()> {
    let initial = pull.map(str::parse::<model::PullRef>).transpose()?;
    let config = config::load()?;
    let client = github::Client::from_environment()?;
    let store = store::Store::open_default()?;
    app::run(client, store, config, initial);
    Ok(())
}
