//! WhiteR VE for the desktop: a native program that draws everything itself with `iced`.

#![forbid(unsafe_code)]
// No console window next to the program on Windows.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod app;
mod behind;
mod browser;
mod chart;
mod consoles;
mod data;
mod dialogs;
mod form;
mod i18n;
mod icons;
mod logo;
mod notices;
mod pages;
mod palette;
mod past;
mod popover;
mod prefs;
#[cfg(test)]
mod sample;
#[cfg(test)]
mod server_tests;
mod session;
mod shell;
#[cfg(test)]
mod tests;
mod theme;
mod ui;
mod work;

use std::cell::Cell;
use std::path::PathBuf;

use anyhow::Context;
use clap::Parser;
use iced::Task;
use tracing::warn;
use tracing_subscriber::EnvFilter;
use whiter_client::Profiles;

use crate::app::{App, Paths};
use crate::prefs::Preferences;

/// Desktop client of WhiteR VE.
#[derive(Parser)]
#[command(name = "whiter-desktop", version, about)]
struct Args {
    /// File with the known clusters, instead of the one of this user.
    #[arg(long)]
    config: Option<PathBuf>,
    /// File with the preferences.
    #[arg(long)]
    preferences: Option<PathBuf>,
}

fn main() -> anyhow::Result<()> {
    let args = Args::parse();
    let filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new("warn,wgpu_hal=error,wgpu_core=error"));
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .init();
    let paths = Paths {
        clusters: args.config.map_or_else(Profiles::default_path, Ok)?,
        preferences: args.preferences.map_or_else(prefs::path, Ok)?,
    };
    // Whoever cannot read an old file can still log in, but it is not lost silently.
    let prefs = Preferences::load(&paths.preferences).unwrap_or_else(|err| {
        warn!(%err, "the preferences are not used");
        Preferences::default()
    });
    let profiles = Profiles::load(&paths.clusters)?;

    let app = App::new(prefs, paths, profiles);
    // It is started once.
    let first = Cell::new(Some(app));
    let boot = move || match first.take() {
        Some(app) => app.boot(),
        None => {
            let nowhere = Paths {
                clusters: PathBuf::new(),
                preferences: PathBuf::new(),
            };
            (
                App::new(Preferences::default(), nowhere, Profiles::default()),
                Task::none(),
            )
        }
    };
    let mut daemon = iced::daemon(boot, App::update, App::view)
        .title(App::title)
        .theme(App::theme)
        .scale_factor(App::scale)
        .subscription(App::subscription)
        .default_font(theme::TEXT)
        .antialiasing(true);
    for font in theme::FONTS {
        daemon = daemon.font(font);
    }
    daemon.run().context("the window cannot be shown")
}
