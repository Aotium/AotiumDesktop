//! aotium's core: every piece of logic that is not tied to a window.
//!
//! Discovery, launch-argument assembly, downloads, Java runtimes, accounts,
//! tokens and cleanup live here. The desktop front-end (`aotium-gui`) is the
//! only consumer.

#[macro_use]
extern crate rust_i18n;

rust_i18n::i18n!("../../data/languages", fallback = "zh_cn");

pub mod accounts;
pub mod aot;
pub mod app;
pub mod app_ids;
pub mod aria2;
pub mod arthas;
pub mod audio;
pub mod cleanup;
pub mod discover;
pub mod error;
pub mod fabric_api;
pub mod fastmenu;
pub mod fsutil;
pub mod http;
pub mod install;
pub mod instance;
mod jar;
pub mod java;
pub mod launch;
pub mod logfile;
pub mod login;
pub mod mappings;
pub mod modpack;
pub mod modrinth;
pub mod music;
pub mod ornithe;
pub mod paths;
pub mod profile;
pub mod remap;
pub mod repair;
#[cfg(target_os = "linux")]
pub mod sandbox;
// The debug filter is a Linux-only tool: it is the sandbox's X11 proxy, run in
// front of an unsandboxed debug launch.
pub mod session;
pub mod settings;
pub mod skin;
pub mod task;
pub mod tinyremapper;
pub mod version;
pub mod version_tree;
#[cfg(target_os = "linux")]
pub mod xfilter_debug;
