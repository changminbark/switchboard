mod adapter;
mod api;
mod archive;
mod attention;
mod changes;
mod choices;
mod daemon;
mod event;
mod ingest;
mod install;
mod layout;
mod link;
mod paths;
mod redact;
mod requests;
mod risk;
mod rust_flags;
mod shell;
mod shim;
mod snapshot;
mod spawns;
mod store;
mod terminal;
mod trash;
mod views;

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use std::os::unix::net::UnixStream;

#[derive(Parser)]
#[command(version, about = "An attention queue for coding agents")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Record events and serve the UI
    Daemon {
        #[arg(long, default_value_t = 4777)]
        port: u16,
    },
    /// Forward one hook payload from stdin (used by the harness, not by you)
    Hook { harness: String },
    /// Add Switchboard's hooks to your agents, after showing the changes
    Install {
        /// Do not ask before writing
        #[arg(long)]
        yes: bool,
    },
    /// Remove the hooks and restore your original settings
    Uninstall {
        #[arg(long)]
        yes: bool,
    },
    /// Show the agents of your other machines on this one's page, over SSH
    Machine {
        #[command(subcommand)]
        what: Machine,
    },
    /// Report to the machine that connected over SSH (used by `sb machine`, not by you)
    Link,
    /// Open the page in your browser
    Open {
        /// Print the address instead, for another browser. It contains the token, so do not share it
        #[arg(long)]
        print: bool,
    },
}

#[derive(Subcommand)]
enum Machine {
    /// Connect a machine, or try again at once. Use the name that `ssh` knows it by. It needs sb too
    Add { name: String },
    /// Disconnect a machine. What was copied from it is kept, and the page offers to connect it again
    Remove { name: String },
    /// Say how each connection is, and what to do about a problem
    List,
}

fn main() -> Result<()> {
    // Handled before anything that could fail or print: a hook must never disturb the agent.
    let mut args = std::env::args().skip(1);
    if args.next().as_deref() == Some("hook") {
        std::panic::set_hook(Box::new(|_| {}));
        let harness = args.next().unwrap_or_default();
        let _ = std::panic::catch_unwind(|| shim::run(&harness));
        return Ok(());
    }
    let paths = paths::Paths::find().context("HOME is not set")?;
    match Cli::parse().command {
        Command::Daemon { port } => daemon::run(&paths, port),
        Command::Hook { .. } => unreachable!("handled above"),
        Command::Link => link::run(&paths),
        Command::Machine { what } => match &what {
            Machine::Add { name } => link::command(&paths, "add", Some(name)),
            Machine::Remove { name } => link::command(&paths, "remove", Some(name)),
            Machine::List => link::command(&paths, "list", None),
        },
        Command::Install { yes } => install::install(&paths, yes),
        Command::Uninstall { yes } => install::uninstall(&paths, yes),
        Command::Open { print } => open(&paths, print),
    }
}

fn open(paths: &paths::Paths, print: bool) -> Result<()> {
    // Only the daemon listens here, while another program could have taken its port since it stopped.
    if UnixStream::connect(paths.socket()).is_err() {
        bail!("Switchboard is not running. Start it with `make start` or `sb daemon`");
    }
    let url = paths.url()?;
    if print {
        println!("{url}");
        return Ok(());
    }
    let opener = if cfg!(target_os = "macos") { "open" } else { "xdg-open" };
    let opened = std::process::Command::new(opener).arg(&url).status().is_ok_and(|s| s.success());
    if !opened {
        bail!("could not open a browser. `sb open --print` shows the address");
    }
    Ok(())
}
