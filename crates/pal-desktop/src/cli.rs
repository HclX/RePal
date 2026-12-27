//! CLI argument parsing, OS profile directory resolution, and Windows console attachment
//! for the unified `repal` native binary.

use crate::assets_bootstrap::try_resolve_local_assets;
use pal_headless::text_mode::{MinimapMode, ObsMode, TextModeConfig};
use std::env;
use std::path::{Path, PathBuf};

pub const DEFAULT_AGENT_PORT: u16 = 9999;
pub const DEFAULT_PACE_MS: u32 = 160;

pub(crate) struct CliConfig {
    pub(crate) user_dir: PathBuf,
    pub(crate) assets_arg: Option<String>,
    pub(crate) packs_dir_arg: Option<PathBuf>,
    pub(crate) assets_url_arg: Option<String>,
    pub(crate) assets_cache_dir: PathBuf,
    pub(crate) assets_root: PathBuf,
    pub(crate) saves_dir: PathBuf,
    pub(crate) config_path: PathBuf,
    pub(crate) hd_mode_override: Option<bool>,
    pub(crate) fullscreen_override: Option<bool>,
    pub(crate) lang_override: Option<pal_core::Language>,
    pub(crate) new_game: bool,
    pub(crate) debug_mode: bool,
    pub(crate) initial_save: Option<PathBuf>,
    pub(crate) initial_replay: Option<PathBuf>,
    pub(crate) initial_scene: Option<u16>,
    pub(crate) listen_addr: Option<String>,
    pub(crate) listen_port: u16,
    pub(crate) pace_ms: u32,
    pub(crate) text_stdio: bool,
    pub(crate) json_mode: bool,
    pub(crate) fog: bool,
    pub(crate) obs_mode: ObsMode,
    pub(crate) minimap_mode: MinimapMode,
    pub(crate) batch_cmds: Option<String>,
    pub(crate) script_file: Option<PathBuf>,
    pub(crate) record_file: Option<PathBuf>,
    pub(crate) keep_going: bool,
    pub(crate) out_dir: PathBuf,
}

pub(crate) enum LaunchMode {
    Gui(CliConfig),
    Text {
        cfg: TextModeConfig,
        assets_cache_dir: PathBuf,
        assets_url_arg: Option<String>,
        can_auto_packs: bool,
    },
    ExportSrt {
        input: PathBuf,
        output: PathBuf,
    },
    ExportVideo {
        input: PathBuf,
        output: PathBuf,
        opts: pal_headless::capture::VideoExportOpts,
        assets_dir: Option<PathBuf>,
        packs_dir: Option<PathBuf>,
        user_dir: PathBuf,
        assets_cache_dir: PathBuf,
        lang: Option<pal_core::Language>,
    },
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum CliExit {
    Help(String),
    Error(String),
}

#[cfg(target_os = "windows")]
fn attach_parent_console() {
    extern "system" {
        fn AttachConsole(dw_process_id: u32) -> i32;
    }
    const ATTACH_PARENT_PROCESS: u32 = 0xFFFF_FFFF;
    unsafe {
        let _ = AttachConsole(ATTACH_PARENT_PROCESS);
    }
}

#[cfg(not(target_os = "windows"))]
fn attach_parent_console() {}

/// Resolve the OS-standard per-user profile data directory (shared via `pal-runtime`).
pub(crate) use pal_runtime::profile::default_user_data_dir;

/// Auto-detect desktop-cached `.rpk` packs at `<assets_cache_dir>/packs` when neither explicit
/// `--packs-dir` nor loose assets are present, ONLY if `pack-manifest.json` matches the
/// compiled-in `assets-lock.json` SHA-256.
pub(crate) fn resolve_cached_packs_dir(assets_cache_dir: &Path) -> Option<PathBuf> {
    let pdir = assets_cache_dir.join("packs");
    crate::assets_bootstrap::cached_packs_match_embedded_lock(&pdir).then_some(pdir)
}

fn next_arg<'a>(args: &'a [String], i: &mut usize, flag: &str) -> Result<&'a str, CliExit> {
    if *i + 1 >= args.len() {
        return Err(CliExit::Error(format!(
            "[repal] missing value for {flag} (run 'repal --help')"
        )));
    }
    *i += 2;
    Ok(&args[*i - 1])
}

fn parse_port_from_addr(addr: &str) -> Option<u16> {
    addr.rsplit_once(':').and_then(|(_, p)| p.parse::<u16>().ok())
}

fn help_text() -> String {
    format!(
        "repal — Unified Native Runtime (GUI | Text Mode | GUI + Text Mode)\n\n\
         MODES:\n\
           repal                           GUI desktop mode (default)\n\
           repal --text                    Headless Text Mode over stdio (no window/DISPLAY)\n\
           repal --text --listen IP:PORT   Headless Text Mode over TCP socket (telnet/nc)\n\
           repal --gui --text              GUI + Text Mode over stdio\n\
           repal --listen IP:PORT          GUI + Text Mode over TCP socket\n\n\
         OPTIONS:\n\
           --json                 Emit strict JSON-Lines responses (default: plain text)\n\
           -c <CMDS>              Run semicolon-separated Text Mode commands and exit\n\
           --script <FILE>        Run commands from a .cmd/.rec file and exit\n\
           --out-dir <DIR>        Output directory for relative `shot` paths\n\
           --keep-going           Continue batch execution after command errors\n\
           --obs <fair|debug>     Observation profile: fair (player-equivalent) or debug (default)\n\
           --fog                  Alias for --obs fair (camera viewport, hidden enemy HP, no /debug)\n\
           --minimap <auto|always|off>  Viewport ASCII minimap cadence (default: auto)\n\
           --record <FILE>        Record executed commands to a .cmd replay file\n\
           --assets <DIR>         Path to local assets directory\n\
           --packs-dir <DIR>      Mount local pack-manifest.json + .rpk asset packs (zero network)\n\
           --assets-cache <DIR>   Hash-keyed asset cache dir\n\
           --assets-url <URL>     Override download URL for the pinned asset archive\n\
           --user-dir <DIR>       Override profile data dir (alias: --profile)\n\
           --saves <DIR>          Directory for local JSON saves\n\
           --config <FILE>        Path to user config JSON\n\
           --new                  Start a new game from Scene 1\n\
           --debug                Enable debug_mode (renders DEBUG ENABLED watermark)\n\
           --save <FILE>          Boot directly into a .json or DOS .rpg save file\n\
           --replay <FILE>        Auto-play a recorded .cmd/.repal.gz replay file\n\
           --replay-export-srt <IN.repal.gz> <OUT.srt>  Export AI thought subtitles to SubRip (.srt)\n\
           --replay-export-video <IN.repal.gz> <OUT.mp4|OUT.gif|DIR>  Render .repal.gz to video/PNG sequence\n\
             [--hd|--retro] [--lang hans|hant|en] [--stride N] [--with-thought] [--no-audio] [--start-tick N] [--end-tick M] [--assets DIR] [--packs-dir DIR]\n\
           --scene <ID>           Jump to a scene ID after loading\n\
           --hd / --retro         Start in 4x HD (1280x800) or 1x Retro (320x200)\n\
           --lang <hans|hant|en>  Initial UI & script language\n\
           --fullscreen           Start in borderless fullscreen mode\n\
           --pace-ms <MS>         Spectator pacing delay in GUI+Text mode (default: {DEFAULT_PACE_MS})"
    )
}

/// Pure, unit-testable CLI parser.
pub(crate) fn parse_cli_from(args: &[String]) -> Result<LaunchMode, CliExit> {
    let mut assets_arg: Option<String> = None;
    let mut packs_dir_arg: Option<PathBuf> = env::var("REPAL_PACKS_DIR")
        .ok()
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);
    let mut assets_url_arg: Option<String> = None;
    let mut user_dir = default_user_data_dir();
    let mut assets_cache_override: Option<PathBuf> = env::var("REPAL_ASSETS_CACHE_DIR")
        .ok()
        .filter(|s| !s.is_empty())
        .or_else(|| env::var("PAL_ASSETS_CACHE_DIR").ok().filter(|s| !s.is_empty()))
        .map(PathBuf::from);
    let mut saves_dir_override: Option<PathBuf> = None;
    let mut config_path_override: Option<PathBuf> = None;
    let mut hd_mode_override: Option<bool> = None;
    let mut fullscreen_override: Option<bool> = None;
    let mut lang_override: Option<pal_core::Language> = None;
    let mut initial_save = None;
    let mut initial_replay = None;
    let mut initial_scene = None;
    let mut agent_port: Option<u16> = None;
    let mut agent_bind = "127.0.0.1".to_string();
    let mut pace_ms: u32 = DEFAULT_PACE_MS;
    let mut want_text = false;
    let mut want_gui = false;
    let mut json_mode = false;
    let mut fog = false;
    let mut obs_mode = ObsMode::Debug;
    let mut minimap_mode = MinimapMode::Auto;
    let mut new_game = false;
    let mut debug_mode = false;
    let mut keep_going = false;
    let mut listen_addr: Option<String> = None;
    let mut batch_cmds: Option<String> = None;
    let mut script_file: Option<PathBuf> = None;
    let mut record_file: Option<PathBuf> = None;
    let mut out_dir_opt: Option<PathBuf> = None;

    let mut i = 1;
    while i < args.len() {
        let flag = args[i].clone();
        match flag.as_str() {
            "--text" => {
                want_text = true;
                i += 1;
            }
            "--gui" => {
                want_gui = true;
                i += 1;
            }
            "--json" => {
                json_mode = true;
                i += 1;
            }
            "--fog" => {
                fog = true;
                obs_mode = ObsMode::Fair;
                i += 1;
            }
            "--obs" => {
                let raw = next_arg(args, &mut i, "--obs")?;
                match raw.to_ascii_lowercase().as_str() {
                    "fair" => {
                        obs_mode = ObsMode::Fair;
                        fog = true;
                    }
                    "debug" => {
                        obs_mode = ObsMode::Debug;
                        fog = false;
                    }
                    _ => {
                        return Err(CliExit::Error(format!(
                            "[repal] invalid --obs '{raw}' (expected fair|debug)"
                        )));
                    }
                }
            }
            "--minimap" => {
                let raw = next_arg(args, &mut i, "--minimap")?;
                minimap_mode = match raw.to_ascii_lowercase().as_str() {
                    "auto" => MinimapMode::Auto,
                    "always" => MinimapMode::Always,
                    "off" | "none" => MinimapMode::Off,
                    _ => {
                        return Err(CliExit::Error(format!(
                            "[repal] invalid --minimap '{raw}' (expected auto|always|off)"
                        )));
                    }
                };
            }
            "--new" => {
                new_game = true;
                i += 1;
            }
            "--debug" => {
                debug_mode = true;
                i += 1;
            }
            "--keep-going" => {
                keep_going = true;
                i += 1;
            }
            "--listen" => {
                listen_addr = Some(next_arg(args, &mut i, "--listen")?.to_string());
            }
            "-c" => {
                want_text = true;
                batch_cmds = Some(next_arg(args, &mut i, "-c")?.to_string());
            }
            "--script" => {
                want_text = true;
                script_file = Some(PathBuf::from(next_arg(args, &mut i, "--script")?));
            }
            "--record" => {
                record_file = Some(PathBuf::from(next_arg(args, &mut i, "--record")?));
            }
            "--out-dir" => {
                out_dir_opt = Some(PathBuf::from(next_arg(args, &mut i, "--out-dir")?));
            }
            "--lang" => {
                let raw = next_arg(args, &mut i, "--lang")?;
                lang_override = Some(parse_language_arg(&raw)?);
            }
            "--assets" => {
                assets_arg = Some(next_arg(args, &mut i, "--assets")?.to_string());
            }
            "--packs-dir" => {
                packs_dir_arg = Some(PathBuf::from(next_arg(args, &mut i, "--packs-dir")?));
            }
            "--assets-url" => {
                assets_url_arg = Some(next_arg(args, &mut i, "--assets-url")?.to_string());
            }
            "--user-dir" | "--profile" => {
                user_dir = PathBuf::from(next_arg(args, &mut i, &flag)?);
            }
            "--assets-cache" => {
                assets_cache_override = Some(PathBuf::from(next_arg(args, &mut i, "--assets-cache")?));
            }
            "--saves" => {
                saves_dir_override = Some(PathBuf::from(next_arg(args, &mut i, "--saves")?));
            }
            "--config" => {
                config_path_override = Some(PathBuf::from(next_arg(args, &mut i, "--config")?));
            }
            "--save" => {
                initial_save = Some(PathBuf::from(next_arg(args, &mut i, "--save")?));
            }
            "--replay" => {
                initial_replay = Some(PathBuf::from(next_arg(args, &mut i, "--replay")?));
            }
            "--replay-export-srt" => {
                if i + 2 >= args.len() {
                    return Err(CliExit::Error(
                        "[repal] usage: --replay-export-srt <in.repal.gz> <out.srt>".to_string(),
                    ));
                }
                let input = PathBuf::from(&args[i + 1]);
                let output = PathBuf::from(&args[i + 2]);
                return Ok(LaunchMode::ExportSrt { input, output });
            }
            "--replay-export-video" => {
                if i + 2 >= args.len() {
                    return Err(CliExit::Error(
                        "[repal] usage: --replay-export-video <in.repal.gz> <out.mp4|out.gif|dir> [--hd|--retro] [--lang hans|hant|en] [--stride N] [--with-thought] [--no-audio] [--start-tick N] [--end-tick M] [--assets dir] [--packs-dir dir]".to_string(),
                    ));
                }
                let input = PathBuf::from(&args[i + 1]);
                let output = PathBuf::from(&args[i + 2]);
                let mut opts = pal_headless::capture::VideoExportOpts {
                    hd_mode: hd_mode_override.unwrap_or(true),
                    ..Default::default()
                };
                let mut export_assets: Option<PathBuf> = assets_arg.as_ref().map(PathBuf::from);
                let mut export_packs: Option<PathBuf> = packs_dir_arg.clone();
                let mut export_lang: Option<pal_core::Language> = lang_override;
                let mut j = i + 3;
                while j < args.len() {
                    match args[j].as_str() {
                        "--hd" => {
                            opts.hd_mode = true;
                            j += 1;
                        }
                        "--retro" => {
                            opts.hd_mode = false;
                            j += 1;
                        }
                        "--lang" => {
                            let raw = next_arg(args, &mut j, "--lang")?;
                            export_lang = Some(parse_language_arg(&raw)?);
                        }
                        "--with-thought" | "--thought" => {
                            opts.with_thought = true;
                            j += 1;
                        }
                        "--no-audio" | "--mute" => {
                            opts.with_audio = false;
                            j += 1;
                        }
                        "--stride" => {
                            let v = next_arg(args, &mut j, "--stride")?;
                            opts.stride = v
                                .parse::<u32>()
                                .ok()
                                .filter(|&n| n >= 1)
                                .ok_or_else(|| CliExit::Error(format!("[repal] invalid --stride '{v}'")))?;
                        }
                        "--start-tick" => {
                            let v = next_arg(args, &mut j, "--start-tick")?;
                            opts.start_tick = v
                                .parse::<u64>()
                                .map_err(|_| CliExit::Error(format!("[repal] invalid --start-tick '{v}'")))?;
                        }
                        "--end-tick" => {
                            let v = next_arg(args, &mut j, "--end-tick")?;
                            opts.end_tick = Some(
                                v.parse::<u64>()
                                    .map_err(|_| CliExit::Error(format!("[repal] invalid --end-tick '{v}'")))?,
                            );
                        }
                        "--assets" => {
                            export_assets = Some(PathBuf::from(next_arg(args, &mut j, "--assets")?));
                        }
                        "--packs-dir" => {
                            export_packs = Some(PathBuf::from(next_arg(args, &mut j, "--packs-dir")?));
                        }
                        other => {
                            return Err(CliExit::Error(format!(
                                "[repal] unknown --replay-export-video option: {other}"
                            )));
                        }
                    }
                }
                let export_cache_dir = assets_cache_override
                    .unwrap_or_else(|| user_dir.join("assets_cache"));
                return Ok(LaunchMode::ExportVideo {
                    input,
                    output,
                    opts,
                    assets_dir: export_assets,
                    packs_dir: export_packs,
                    user_dir,
                    assets_cache_dir: export_cache_dir,
                    lang: export_lang,
                });
            }
            "--scene" => {
                let raw = next_arg(args, &mut i, "--scene")?;
                let Ok(sc) = raw.parse::<u16>() else {
                    return Err(CliExit::Error(format!(
                        "[repal] invalid --scene '{raw}' (expected integer)"
                    )));
                };
                initial_scene = Some(sc);
            }
            "--agent-port" => {
                let raw = next_arg(args, &mut i, "--agent-port")?;
                let Ok(port) = raw.parse::<u16>() else {
                    return Err(CliExit::Error(format!(
                        "[repal] invalid --agent-port '{raw}' (expected u16)"
                    )));
                };
                agent_port = Some(port);
            }
            "--agent-lan" => {
                agent_bind = "0.0.0.0".to_string();
                if agent_port.is_none() {
                    agent_port = Some(DEFAULT_AGENT_PORT);
                }
                i += 1;
            }
            "--agent-bind" => {
                agent_bind = next_arg(args, &mut i, "--agent-bind")?.to_string();
                if agent_port.is_none() {
                    agent_port = Some(DEFAULT_AGENT_PORT);
                }
            }
            "--agent-pace-ms" | "--pace-ms" => {
                let raw = next_arg(args, &mut i, &flag)?;
                let Ok(ms) = raw.parse::<u32>() else {
                    return Err(CliExit::Error(format!(
                        "[repal] invalid {flag} '{raw}' (expected integer ms)"
                    )));
                };
                pace_ms = ms;
            }
            "--retro" => {
                hd_mode_override = Some(false);
                i += 1;
            }
            "--hd" => {
                hd_mode_override = Some(true);
                i += 1;
            }
            "--fullscreen" => {
                fullscreen_override = Some(true);
                i += 1;
            }
            "--windowed" => {
                fullscreen_override = Some(false);
                i += 1;
            }
            "-h" | "--help" => {
                return Err(CliExit::Help(help_text()));
            }
            other => {
                return Err(CliExit::Error(format!(
                    "[repal] unknown argument: {other} (run 'repal --help')"
                )));
            }
        }
    }

    // Normalize legacy `--agent-port` / `--agent-bind` / `--agent-lan` into `--listen`.
    if listen_addr.is_none() {
        if let Some(port) = agent_port {
            listen_addr = Some(format!("{agent_bind}:{port}"));
        }
    }
    let listen_port = listen_addr
        .as_deref()
        .and_then(parse_port_from_addr)
        .or(agent_port)
        .unwrap_or(DEFAULT_AGENT_PORT);

    // Reject contradictory `--debug` + `--obs fair` / `--fog` launch combinations (#252).
    if debug_mode && (fog || obs_mode == ObsMode::Fair) {
        return Err(CliExit::Error(
            "[repal] --debug cannot be combined with --obs fair / --fog".to_string(),
        ));
    }

    let profile = pal_runtime::profile::ProfilePaths::from_user_dir(user_dir.clone());
    let assets_cache_dir = assets_cache_override.unwrap_or(profile.assets_cache_dir.clone());
    let saves_dir = saves_dir_override.unwrap_or(profile.saves_dir.clone());
    let config_path = config_path_override.unwrap_or(profile.config_path.clone());

    // Pure headless Text Mode (`--text` without `--gui`)
    if want_text && !want_gui {
        let user_cfg = pal_runtime::profile::UserConfig::load(&config_path);
        let local_assets = try_resolve_local_assets(assets_arg.as_deref(), &assets_cache_dir);
        let can_auto_packs =
            packs_dir_arg.is_none() && assets_arg.is_none() && local_assets.is_none();
        let auto_packs = if can_auto_packs {
            resolve_cached_packs_dir(&assets_cache_dir)
        } else {
            None
        };
        let packs_dir = packs_dir_arg.or(auto_packs);
        let resolved_assets = local_assets.unwrap_or_else(|| {
            assets_arg
                .as_deref()
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("site/assets"))
        });
        // When serving sockets (`--listen`), default out_dir to a dedicated `<user_dir>/agent_out`
        // directory rather than CWD `.` so desktop/daemon launches never expose `$HOME` (#236).
        let out_dir = out_dir_opt.unwrap_or_else(|| {
            if listen_addr.is_some() {
                profile.agent_out_dir()
            } else {
                PathBuf::from(".")
            }
        });
        let loose_overlay = assets_arg.as_deref().map(PathBuf::from);
        let replays_dir = Some(profile.replays_dir(crate::updater::current_version()));
        let bug_reports_dir = Some(profile.bug_reports_dir());
        let lan_token_path = Some(profile.lan_token_path());
        return Ok(LaunchMode::Text {
            cfg: TextModeConfig {
                assets_root: resolved_assets,
                packs_dir,
                loose_overlay,
                user_dir: Some(user_dir),
                saves_dir: Some(saves_dir),
                config_path: Some(config_path),
                replays_dir,
                bug_reports_dir,
                lan_token_path,
                json_mode,
                hd_mode: hd_mode_override.unwrap_or(user_cfg.hd_mode),
                lang: lang_override.unwrap_or(user_cfg.lang),
                fog,
                obs_mode,
                minimap_mode,
                new_game,
                debug_mode,
                save_path: initial_save,
                scene_id: initial_scene,
                listen_addr,
                batch_cmds,
                script_file,
                record_file,
                keep_going,
                out_dir,
                shutdown_check: None,
            },
            assets_cache_dir,
            assets_url_arg,
            can_auto_packs,
        });
    }

    let text_stdio = want_gui
        && want_text
        && listen_addr.is_none()
        && batch_cmds.is_none()
        && script_file.is_none();
    // GUI mode can toggle Agent Mode on at runtime, so default out_dir to `<user_dir>/agent_out`
    // rather than CWD `.` unless `--out-dir` was explicitly provided (#236).
    let out_dir = out_dir_opt.unwrap_or_else(|| user_dir.join("agent_out"));
    Ok(LaunchMode::Gui(CliConfig {
        user_dir,
        assets_arg,
        packs_dir_arg,
        assets_url_arg,
        assets_cache_dir,
        assets_root: PathBuf::new(),
        saves_dir,
        config_path,
        hd_mode_override,
        fullscreen_override,
        lang_override,
        new_game,
        debug_mode,
        initial_save,
        initial_replay,
        initial_scene,
        listen_addr,
        listen_port,
        pace_ms,
        text_stdio,
        json_mode,
        fog,
        obs_mode,
        minimap_mode,
        batch_cmds,
        script_file,
        record_file,
        keep_going,
        out_dir,
    }))
}

pub(crate) fn parse_cli() -> LaunchMode {
    let args: Vec<String> = env::args().collect();
    if args.iter().skip(1).any(|a| {
        matches!(
            a.as_str(),
            "--text" | "-c" | "--script" | "--listen" | "--replay-export-srt" | "--replay-export-video" | "-h" | "--help"
        )
    }) {
        attach_parent_console();
    }
    match parse_cli_from(&args) {
        Ok(mode) => mode,
        Err(CliExit::Help(msg)) => {
            println!("{msg}");
            std::process::exit(0);
        }
        Err(CliExit::Error(msg)) => {
            eprintln!("{msg}");
            std::process::exit(1);
        }
    }
}

fn parse_language_arg(raw: &str) -> Result<pal_core::Language, CliExit> {
    match raw.to_ascii_lowercase().as_str() {
        "en" | "english" => Ok(pal_core::Language::En),
        "hant" | "zh-tw" | "tw" => Ok(pal_core::Language::ZhHant),
        "hans" | "zh-cn" | "cn" => Ok(pal_core::Language::ZhHans),
        _ => Err(CliExit::Error(format!(
            "[repal] invalid --lang '{raw}' (expected hans|hant|en)"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn argv(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn cli_rejects_unknown_flags_and_missing_values() {
        assert!(matches!(
            parse_cli_from(&argv(&["repal", "--bogus"])),
            Err(CliExit::Error(_))
        ));
        assert!(matches!(
            parse_cli_from(&argv(&["repal", "--text", "--save"])),
            Err(CliExit::Error(_))
        ));
        assert!(matches!(
            parse_cli_from(&argv(&["repal", "--scene", "not_a_number"])),
            Err(CliExit::Error(_))
        ));
    }

    #[test]
    fn cli_three_orthogonal_modes_and_listen_port_sync() {
        // Pure headless text
        match parse_cli_from(&argv(&["repal", "--text", "--json", "--new"])) {
            Ok(LaunchMode::Text { cfg, .. }) => {
                assert!(cfg.json_mode);
                assert!(cfg.new_game);
            }
            _ => panic!("expected headless Text mode"),
        }

        // GUI + Text socket with custom port & --new preserved
        match parse_cli_from(&argv(&[
            "repal",
            "--listen",
            "127.0.0.1:8888",
            "--new",
            "--pace-ms",
            "250",
        ])) {
            Ok(LaunchMode::Gui(cfg)) => {
                assert_eq!(cfg.listen_addr.as_deref(), Some("127.0.0.1:8888"));
                assert_eq!(cfg.listen_port, 8888);
                assert!(cfg.new_game);
                assert_eq!(cfg.pace_ms, 250);
                assert!(!cfg.text_stdio);
            }
            _ => panic!("expected GUI+Text socket mode"),
        }

        // GUI + Text stdio
        match parse_cli_from(&argv(&["repal", "--gui", "--text"])) {
            Ok(LaunchMode::Gui(cfg)) => {
                assert!(cfg.text_stdio);
                assert_eq!(cfg.pace_ms, DEFAULT_PACE_MS);
            }
            _ => panic!("expected GUI+Text stdio mode"),
        }

        // --obs fair / --fog / --obs debug (#224)
        match parse_cli_from(&argv(&["repal", "--text", "--obs", "fair"])) {
            Ok(LaunchMode::Text { cfg, .. }) => {
                assert_eq!(cfg.obs_mode, ObsMode::Fair);
                assert!(cfg.fog);
            }
            _ => panic!("expected fair text mode"),
        }
        match parse_cli_from(&argv(&["repal", "--text", "--fog"])) {
            Ok(LaunchMode::Text { cfg, .. }) => {
                assert_eq!(cfg.obs_mode, ObsMode::Fair);
            }
            _ => panic!("expected --fog alias for fair mode"),
        }
        assert!(matches!(
            parse_cli_from(&argv(&["repal", "--text", "--obs", "invalid"])),
            Err(CliExit::Error(_))
        ));

        // #236: GUI and headless `--listen` default out_dir to `<user_dir>/agent_out` (not CWD `.`).
        match parse_cli_from(&argv(&["repal", "--listen", "127.0.0.1:9999"])) {
            Ok(LaunchMode::Gui(cfg)) => {
                assert_eq!(cfg.out_dir, cfg.user_dir.join("agent_out"));
            }
            _ => panic!("expected GUI mode"),
        }
        match parse_cli_from(&argv(&["repal", "--text", "--listen", "127.0.0.1:9999"])) {
            Ok(LaunchMode::Text { cfg, .. }) => {
                assert_ne!(cfg.out_dir, PathBuf::from("."));
                assert!(cfg.out_dir.ends_with("agent_out"));
            }
            _ => panic!("expected headless listen mode"),
        }
        match parse_cli_from(&argv(&["repal", "--text", "--listen", "127.0.0.1:9999", "--out-dir", "/tmp/custom_out"])) {
            Ok(LaunchMode::Text { cfg, .. }) => {
                assert_eq!(cfg.out_dir, PathBuf::from("/tmp/custom_out"));
            }
            _ => panic!("expected explicit --out-dir override"),
        }
        match parse_cli_from(&argv(&["repal", "--replay-export-srt", "in.repal", "out.srt"])) {
            Ok(LaunchMode::ExportSrt { input, output }) => {
                assert_eq!(input, PathBuf::from("in.repal"));
                assert_eq!(output, PathBuf::from("out.srt"));
            }
            _ => panic!("expected ExportSrt mode"),
        }
        assert!(matches!(
            parse_cli_from(&argv(&["repal", "--replay-export-srt", "only_one.repal"])),
            Err(CliExit::Error(_))
        ));

        // #63: `--replay-export-video` inherits pre-flag `--packs-dir` and lets trailing `--packs-dir` override.
        match parse_cli_from(&argv(&[
            "repal",
            "--packs-dir",
            "/tmp/p1",
            "--replay-export-video",
            "in.repal.gz",
            "out.mp4",
        ])) {
            Ok(LaunchMode::ExportVideo { packs_dir, .. }) => {
                assert_eq!(packs_dir, Some(PathBuf::from("/tmp/p1")));
            }
            _ => panic!("expected ExportVideo inheriting --packs-dir"),
        }
        match parse_cli_from(&argv(&[
            "repal",
            "--packs-dir",
            "/tmp/p1",
            "--replay-export-video",
            "in.repal.gz",
            "out.mp4",
            "--packs-dir",
            "/tmp/p2",
        ])) {
            Ok(LaunchMode::ExportVideo { packs_dir, .. }) => {
                assert_eq!(packs_dir, Some(PathBuf::from("/tmp/p2")));
            }
            _ => panic!("expected trailing --packs-dir to override"),
        }

        match parse_cli_from(&argv(&[
            "repal",
            "--lang",
            "hans",
            "--replay-export-video",
            "in.repal.gz",
            "out.mp4",
        ])) {
            Ok(LaunchMode::ExportVideo { lang, .. }) => {
                assert_eq!(lang, Some(pal_core::Language::ZhHans));
            }
            _ => panic!("expected ExportVideo inheriting --lang"),
        }
        match parse_cli_from(&argv(&[
            "repal",
            "--lang",
            "hans",
            "--replay-export-video",
            "in.repal.gz",
            "out.mp4",
            "--lang",
            "en",
        ])) {
            Ok(LaunchMode::ExportVideo { lang, .. }) => {
                assert_eq!(lang, Some(pal_core::Language::En));
            }
            _ => panic!("expected trailing --lang to override"),
        }
    }

    #[test]
    fn resolve_cached_packs_dir_requires_manifest_matching_embedded_lock() {
        let tmp = std::env::temp_dir().join(format!("repal_cli_packs_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(tmp.join("packs")).unwrap();
        assert_eq!(resolve_cached_packs_dir(&tmp), None);
        // Stale / unverified manifest must NOT be auto-mounted.
        std::fs::write(tmp.join("packs/pack-manifest.json"), "{}").unwrap();
        assert_eq!(resolve_cached_packs_dir(&tmp), None);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn user_dir_flag_unifies_profile_paths_across_gui_and_headless_text() {
        let tmp = std::env::temp_dir().join(format!("repal_cli_profile_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let ucfg = pal_runtime::profile::UserConfig {
            hd_mode: false,
            lang: pal_core::Language::En,
            ..Default::default()
        };
        ucfg.save(&tmp.join("config.json"));

        // Headless --text honors --user-dir, --saves, config.json, and sets replays/bug_reports/token paths.
        let custom_saves = tmp.join("custom_saves");
        match parse_cli_from(&argv(&[
            "repal",
            "--text",
            "--saves",
            custom_saves.to_str().unwrap(),
            "--user-dir",
            tmp.to_str().unwrap(),
        ])) {
            Ok(LaunchMode::Text { cfg, .. }) => {
                assert_eq!(cfg.user_dir.as_deref(), Some(tmp.as_path()));
                assert_eq!(cfg.saves_dir.as_deref(), Some(custom_saves.as_path()));
                assert_eq!(cfg.config_path, Some(tmp.join("config.json")));
                assert_eq!(cfg.bug_reports_dir, Some(tmp.join("bug_reports")));
                assert_eq!(cfg.lan_token_path, Some(tmp.join("agent_lan_token.txt")));
                let rdir = cfg.replays_dir.expect("replays_dir must be populated");
                assert_eq!(rdir.parent(), Some(tmp.join("replays").as_path()));
                assert!(
                    rdir.file_name().and_then(|s| s.to_str()).is_some_and(|s| s.starts_with('v')),
                    "unexpected replays_dir: {rdir:?}"
                );
                assert!(!cfg.hd_mode, "headless --text must inherit hd_mode from config.json");
                assert_eq!(cfg.lang, pal_core::Language::En, "headless --text must inherit lang from config.json");
            }
            _ => panic!("expected LaunchMode::Text"),
        }

        // Explicit CLI flags still override config.json.
        match parse_cli_from(&argv(&[
            "repal",
            "--text",
            "--profile",
            tmp.to_str().unwrap(),
            "--hd",
            "--lang",
            "hans",
        ])) {
            Ok(LaunchMode::Text { cfg, .. }) => {
                assert!(cfg.hd_mode);
                assert_eq!(cfg.lang, pal_core::Language::ZhHans);
                assert_eq!(cfg.saves_dir, Some(tmp.join("saves")));
            }
            _ => panic!("expected LaunchMode::Text"),
        }

        // GUI resolves the exact same profile root.
        match parse_cli_from(&argv(&["repal", "--user-dir", tmp.to_str().unwrap()])) {
            Ok(LaunchMode::Gui(cfg)) => {
                assert_eq!(cfg.user_dir, tmp);
                assert_eq!(cfg.saves_dir, tmp.join("saves"));
                assert_eq!(cfg.config_path, tmp.join("config.json"));
            }
            _ => panic!("expected LaunchMode::Gui"),
        }

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
