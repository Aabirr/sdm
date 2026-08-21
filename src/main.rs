mod cli;
mod core;
mod gui;
mod intake;
mod net;
mod render;

use anyhow::Result;
use clap::Parser;

#[derive(Parser)]
#[command(name = "sdm", version, about = "sdm — a download manager")]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(clap::Subcommand)]
enum Command {
    Gui,
    #[command(flatten)]
    Cli(cli::Command),
}

fn main() -> Result<()> {
    let cli = Cli::parse();

    match cli.command {
        Some(Command::Gui) | None => gui::launch().map_err(Into::into),
        Some(Command::Cli(cmd)) => {
            let cli_wrapper = cli::Cli { command: cmd };
            cli::run(cli_wrapper)
        }
    }
}
