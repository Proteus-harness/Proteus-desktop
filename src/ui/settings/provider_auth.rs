//! Module-owned sign-in commands for a verified local provider executable.
use std::{
    collections::HashMap,
    io::{Read, Seek, SeekFrom},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use anyhow::{Context as _, Result, bail, ensure};
use gpui_kit::component::*;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use proteus_contracts::app_protocol::config_builder::ConfigBuilderSnapshot;
use serde_json::{Map, Value};

use super::{SettingsView, widgets::hashed_id};
use crate::ui::kit::ButtonLabel as _;
use crate::{catalog::connections, settings::catalog::PageId, ui::kit};

#[derive(Clone)]
struct Connection {
    command: Vec<String>,
    auth: connections::Authentication,
    credential_file: Option<String>,
    cwd: PathBuf,
}

struct Entry {
    connection: Connection,
    authenticated: bool,
    busy: bool,
    cancel: Arc<AtomicBool>,
}

impl Drop for Entry {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
    }
}

/// Immutable inputs for one background provider status probe. The full
/// settings snapshot remains on the UI owner; only the exact selected config
/// and ordered plugin command/export multiplicities cross this boundary.
struct ProbeInput {
    plugins: Vec<ProbePlugin>,
    config: Option<Map<String, Value>>,
}

struct ProbePlugin {
    command: String,
    matching_exports: usize,
}

impl ProbeInput {
    fn capture(snapshot: &ConfigBuilderSnapshot, provider: &str) -> Self {
        let plugins = snapshot
            .plugins
            .iter()
            .map(|plugin| ProbePlugin {
                command: plugin.command.clone(),
                matching_exports: plugin
                    .exports
                    .iter()
                    .filter(|export| export.slot == "model" && export.id == provider)
                    .count(),
            })
            .collect();
        let config = snapshot
            .module_config
            .get("model")
            .and_then(|config| config.get(provider))
            .and_then(Value::as_object)
            .cloned();
        Self { plugins, config }
    }
}

#[derive(Default)]
pub(super) struct State {
    revision: Option<u64>,
    checked: std::collections::HashSet<String>,
    generation: u64,
    entries: HashMap<String, Entry>,
}

impl State {
    pub(super) fn invalidate_discovery(&mut self) {
        self.revision = None;
    }

    fn accept_probe(&mut self, generation: u64, entries: HashMap<String, Entry>) -> bool {
        if self.generation != generation {
            return false;
        }
        self.entries.extend(entries);
        true
    }
}

impl Drop for State {
    fn drop(&mut self) {
        for entry in self.entries.values() {
            entry.cancel.store(true, Ordering::Release);
        }
    }
}

impl SettingsView {
    pub(super) fn prepare_provider_auth(&mut self, cx: &mut Context<Self>) {
        if self.page != PageId::Providers {
            return;
        }
        if self.provider_auth.revision != Some(self.profile_revision) {
            self.provider_auth.entries.clear();
            self.provider_auth.checked.clear();
            self.provider_auth.revision = Some(self.profile_revision);
            self.provider_auth.generation = self.provider_auth.generation.wrapping_add(1);
        }
        let Some(provider) = self.selected_provider() else {
            return;
        };
        if self.provider_auth.checked.contains(provider)
            || !self
                .snapshot()
                .is_some_and(|s| s.model_modules.iter().any(|m| m.id == provider))
        {
            return;
        }
        let provider = provider.to_owned();
        let Some(profile) = &self.context.profile else {
            return;
        };
        let Some(cwd) = self
            .workspace
            .read_with(cx, |workspace, _| {
                workspace.provider_auth_workspace(profile.api.connection_id())
            })
            .ok()
            .flatten()
        else {
            return;
        };
        let Some(snapshot) = self.snapshot() else {
            return;
        };
        let probe = ProbeInput::capture(snapshot, &provider);
        let Some(discovery) = self.provider_templates.discovery.clone() else {
            return;
        };
        self.provider_auth.checked.insert(provider.clone());
        let generation = self.provider_auth.generation;
        cx.spawn(async move |this, cx| {
            let entries = cx
                .background_executor()
                .spawn(async move { probe_provider_auth(probe, provider, &discovery, cwd) })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.provider_auth.accept_probe(generation, entries) {
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(super) fn provider_auth_action(&self, id: &str, cx: &Context<Self>) -> Option<AnyElement> {
        let entry = self.provider_auth.entries.get(id)?;
        let changed = self.draft.module_config("model", id)
            != self.baseline.module_config("model", id)
            || self.editors.form_error("model", id)
            || self.json_error("model", id);
        let id = id.to_owned();
        let label = if entry.busy {
            "Отменить вход"
        } else if entry.authenticated {
            "Войти заново"
        } else {
            "Войти"
        };
        let action = kit::button(hashed_id("provider-auth", &id))
            .faded_label(label)
            .settings_control(cx)
            .xsmall()
            .disabled(changed && !entry.busy)
            .on_click(cx.listener(move |this, _, _, cx| this.sign_in_provider(&id, cx)));
        Some(
            h_flex()
                .max_w_full()
                .flex_wrap()
                .gap_2()
                .items_center()
                .when((entry.authenticated || changed) && !entry.busy, |line| {
                    line.child(
                        div()
                            .flex_none()
                            .whitespace_nowrap()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(if changed {
                                "Сохраните изменения перед входом"
                            } else {
                                "Вход выполнен"
                            }),
                    )
                })
                .child(action)
                .into_any_element(),
        )
    }

    fn sign_in_provider(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(entry) = self.provider_auth.entries.get_mut(id) else {
            return;
        };
        if entry.busy {
            entry.cancel.store(true, Ordering::Release);
            return;
        }
        entry.busy = true;
        entry.cancel = Arc::new(AtomicBool::new(false));
        let cancel = entry.cancel.clone();
        let connection = entry.connection.clone();
        let id = id.to_owned();
        let generation = self.provider_auth.generation;
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { run(&connection, "login", &cancel) })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.provider_auth.generation != generation {
                    return;
                }
                if let Some(entry) = this.provider_auth.entries.get_mut(&id) {
                    entry.busy = false;
                    match result {
                        Ok(authenticated) => {
                            entry.authenticated = authenticated;
                            this.show_feedback("Вход выполнен", false, cx);
                        }
                        Err(error) => this.show_feedback(error.to_string(), true, cx),
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
}

fn probe_provider_auth(
    probe: ProbeInput,
    provider: String,
    discovery: &connections::Discovery,
    cwd: PathBuf,
) -> HashMap<String, Entry> {
    let mut result = HashMap::new();
    for plugin in &probe.plugins {
        let Some(program) = resolve_program(&plugin.command) else {
            continue;
        };
        // Preserve one resolution per plugin even with no match,
        // and one status attempt per matching export in order.
        for _ in 0..plugin.matching_exports {
            let Some(config) = probe.config.as_ref() else {
                continue;
            };
            let Some(choice) = discovery.choices.iter().find(|choice| {
                choice.template.auth.is_some()
                    && resolve_program(&choice.command[0]).as_ref()
                        == Some(&program)
                    && choice.template.module_config.as_object().is_some_and(
                        |expected| {
                            expected
                                .iter()
                                .all(|(key, value)| config.get(key) == Some(value))
                        },
                    )
            }) else {
                continue;
            };
            let auth = choice.template.auth.clone().unwrap();
            let credential_file = match config.get(&auth.credential_file_key) {
                Some(Value::String(path)) if expand_path(path).is_ok() => {
                    Some(path.clone())
                }
                Some(_) => continue,
                None => None,
            };
            let connection = Connection {
                command: choice.command.clone(),
                credential_file,
                auth,
                cwd: cwd.clone(),
            };
            let cancel = Arc::new(AtomicBool::new(false));
            let authenticated =
                run(&connection, "status", &cancel).unwrap_or(false);
            result.insert(
                provider.clone(),
                Entry {
                    connection,
                    authenticated,
                    busy: false,
                    cancel,
                },
            );
        }
    }
    result
}

fn resolve_program(command: &str) -> Option<PathBuf> {
    let path = Path::new(command);
    if path.is_absolute() {
        return path.canonicalize().ok();
    }
    if command.contains('/') {
        return None;
    }
    let backend = crate::backend::proteus_binary();
    let binary_dir = backend.parent().filter(|path| !path.as_os_str().is_empty());
    binary_dir
        .and_then(|dir| dir.join(command).canonicalize().ok())
        .or_else(|| {
            std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
                .find_map(|dir| dir.join(command).canonicalize().ok())
        })
}

fn run(connection: &Connection, action: &str, cancel: &AtomicBool) -> Result<bool> {
    ensure!(!cancel.load(Ordering::Acquire), "Вход отменён");
    let (program, arguments) = connection
        .command
        .split_first()
        .context("У модуля нет команды входа")?;
    let output_path =
        std::env::temp_dir().join(format!("proteus-provider-auth-{}", uuid::Uuid::new_v4()));
    let mut output = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&output_path)?;
    std::fs::remove_file(output_path)?;
    let mut command = Command::new(program);
    command
        .args(arguments)
        .args(&connection.auth.command)
        .current_dir(&connection.cwd);
    if let Some(path) = &connection.credential_file {
        command.arg("--auth-file").arg(expand_path(path)?);
    }
    command
        .arg("--json")
        .arg(action)
        .stdin(Stdio::null())
        .stdout(output.try_clone()?)
        .stderr(Stdio::null());
    let mut child = OwnedChild(
        command
            .spawn()
            .context("Не удалось запустить вход провайдера")?,
    );
    let timeout = if action == "login" {
        Duration::from_secs(15 * 60 + 5)
    } else {
        Duration::from_secs(10)
    };
    let start = Instant::now();
    loop {
        if cancel.load(Ordering::Acquire) || start.elapsed() > timeout {
            let _ = child.0.kill();
            let _ = child.0.wait();
            bail!(if cancel.load(Ordering::Acquire) {
                "Вход отменён"
            } else {
                "Истекло время входа"
            });
        }
        if let Some(status) = child.0.try_wait()? {
            ensure!(
                status.success(),
                "Не удалось войти. Повторите вход через провайдера."
            );
            break;
        }
        ensure!(
            output.metadata()?.len() <= 64 * 1024,
            "Ответ авторизации слишком большой"
        );
        std::thread::sleep(Duration::from_millis(100));
    }
    if action == "login" {
        let authenticated = run(connection, "status", cancel)?;
        ensure!(authenticated, "Вход не завершён");
        return Ok(true);
    }
    output.seek(SeekFrom::Start(0))?;
    let mut json = String::new();
    output.take(64 * 1024 + 1).read_to_string(&mut json)?;
    let response: Value =
        serde_json::from_str(&json).context("Модуль не вернул состояние входа")?;
    response
        .get("authenticated")
        .and_then(Value::as_bool)
        .context("Модуль не вернул состояние входа")
}

struct OwnedChild(std::process::Child);

impl Drop for OwnedChild {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn expand_path(path: &str) -> Result<PathBuf> {
    ensure!(
        !path.is_empty() && !path.chars().any(char::is_control),
        "Неверный путь авторизации"
    );
    for prefix in ["~", "$HOME", "${HOME}"] {
        if path == prefix {
            return Ok(PathBuf::from(
                std::env::var_os("HOME").context("HOME не задан")?,
            ));
        }
    }
    for prefix in ["~/", "$HOME/", "${HOME}/"] {
        if let Some(relative) = path.strip_prefix(prefix) {
            return Ok(
                PathBuf::from(std::env::var_os("HOME").context("HOME не задан")?).join(relative),
            );
        }
    }
    let path = PathBuf::from(path);
    ensure!(
        path.is_absolute(),
        "Для входа укажите абсолютный путь файла авторизации"
    );
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[::core::prelude::v1::test]
    fn module_login_uses_its_metadata_and_exact_configured_file_then_checks_status() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("build/verification")
            .join(format!("provider-auth-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let script = root.join("module.py");
        let transcript = root.join("arguments");
        std::fs::write(
            &script,
            r#"#!/usr/bin/env python3
import json, pathlib, sys
with pathlib.Path('arguments').open('a') as out:
    out.write(json.dumps(sys.argv[1:]) + '\n')
print(json.dumps({'authenticated': True}))
"#,
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700)).unwrap();
        let connection = Connection {
            command: vec![script.to_str().unwrap().into()],
            auth: connections::Authentication {
                command: vec!["custom-auth".into()],
                credential_file_key: "credentials".into(),
            },
            credential_file: Some(root.join("credentials.json").to_str().unwrap().into()),
            cwd: root.clone(),
        };
        assert!(run(&connection, "login", &AtomicBool::new(false)).unwrap());
        let records: Vec<Value> = std::fs::read_to_string(transcript)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(
            records,
            vec![
                serde_json::json!([
                    "custom-auth",
                    "--auth-file",
                    root.join("credentials.json"),
                    "--json",
                    "login"
                ]),
                serde_json::json!([
                    "custom-auth",
                    "--auth-file",
                    root.join("credentials.json"),
                    "--json",
                    "status"
                ]),
            ]
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    fn plugin(id: &str, command: &str, exports: &[(&str, &str, bool)])
        -> proteus_contracts::app_protocol::config_builder::ConfigBuilderPlugin
    {
        use proteus_contracts::app_protocol::config_builder::{ConfigBuilderPlugin, ConfigBuilderPluginExport};
        ConfigBuilderPlugin {
            id: id.into(), command: command.into(), description: None, icon: None,
            exports: exports.iter().map(|(slot, id, active)| ConfigBuilderPluginExport {
                slot: (*slot).into(), id: (*id).into(), active: *active,
                description: None, config_schema: None,
            }).collect(),
            tool_packs: Vec::new(),
        }
    }

    #[::core::prelude::v1::test]
    fn probe_capture_owns_only_selected_config_and_ordered_command_multiplicities() {
        let selected = serde_json::json!({"route":"current","credentials":"/synthetic/file","nested":[1,2]});
        let mut snapshot = ConfigBuilderSnapshot::default();
        snapshot.module_config.insert("model".into(), [
            ("target".into(), selected.clone()),
            ("other".into(), serde_json::json!({"unrelated": "other"})),
        ].into());
        // Actual hook.instructions schema accepts nonblank multiline text with
        // append/prepend placement; this is unrelated to the model auth probe.
        snapshot.module_config.insert("hook".into(), [(
            "hook.instructions".into(), serde_json::json!({"text":"x".repeat(1024*1024),"placement":"append"})
        )].into());
        snapshot.plugins = vec![
            plugin("zero", "/zero", &[("tool","target",true)]),
            plugin("two", "/two", &[("model","target",false),("model","other",true),("model","target",true)]),
            plugin("one", "/one", &[("model","target",true)]),
        ];
        let wire = serde_json::to_vec(&snapshot).unwrap();
        assert!(wire.len() < 8*1024*1024);
        let mut snapshot: ConfigBuilderSnapshot = serde_json::from_slice(&wire).unwrap();
        drop(wire);
        let captured = ProbeInput::capture(&snapshot, "target");
        assert_eq!(captured.plugins.iter().map(|p| (p.command.as_str(),p.matching_exports)).collect::<Vec<_>>(),
            [("/zero",0),("/two",2),("/one",1)]);
        assert_eq!(captured.config.as_ref(), selected.as_object());
        // A later UI edit/reload cannot change the worker's captured inputs.
        snapshot.module_config.clear();
        snapshot.plugins.clear();
        assert_eq!(captured.config.as_ref(), selected.as_object());
        assert_eq!(captured.plugins[1].matching_exports,2);
        assert!(ProbeInput::capture(&snapshot,"target").config.is_none());
        snapshot.module_config.insert("model".into(), [("target".into(),Value::Bool(true))].into());
        assert!(ProbeInput::capture(&snapshot,"target").config.is_none());
    }

    #[::core::prelude::v1::test]
    fn projected_probe_preserves_duplicate_status_order_template_and_generation() {
        let root = tempfile::tempdir().unwrap();
        let cwd = root.path().to_owned();
        let script = |name: &str| {
            let file = cwd.join(name);
            std::fs::write(&file, r#"#!/usr/bin/env python3
import json, pathlib, sys
with pathlib.Path('arguments').open('a') as out:
    out.write(json.dumps([pathlib.Path(sys.argv[0]).name, *sys.argv[1:]]) + '\n')
print(json.dumps({'authenticated': True}))
"#).unwrap();
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o700)).unwrap();
            file.to_str().unwrap().to_owned()
        };
        let unrelated = script("unrelated.py");
        let first = script("first.py");
        let last = script("last.py");
        let missing = cwd.join("missing.py").to_str().unwrap().to_owned();
        let make_choice = |id: &str, command: &str, auth: Option<&str>, route: &str| connections::Choice {
            package: "synthetic".into(), command: vec![command.into()], icon: None,
            template: connections::Template {
                id:id.into(),title:id.into(),description:String::new(),module_id:"target".into(),
                module_config:serde_json::json!({"route":route}),env_allowlist:Vec::new(),
                auth:auth.map(|cmd| connections::Authentication {command:vec![cmd.into()],credential_file_key:"credentials".into()}),
            },
            named:true,
        };
        let discovery = connections::Discovery { choices:vec![
            make_choice("no-auth",&first,None,"chosen"),
            make_choice("mismatch",&first,Some("must-not-run"),"different"),
            make_choice("first-valid",&first,Some("first-auth"),"chosen"),
            make_choice("later-valid",&first,Some("must-not-run"),"chosen"),
            make_choice("last",&last,Some("last-auth"),"chosen"),
            make_choice("unrelated",&unrelated,Some("must-not-run"),"chosen"),
        ],problems:Vec::new() };
        let file = cwd.join("credentials.json");
        let mut snapshot = ConfigBuilderSnapshot::default();
        snapshot.module_config.insert("model".into(),[("target".into(),serde_json::json!({"route":"chosen","credentials":file}))].into());
        snapshot.plugins=vec![
            plugin("unrelated",&unrelated,&[("tool","target",true),("model","other",true)]),
            plugin("first",&first,&[("model","target",true),("model","target",false)]),
            plugin("missing",&missing,&[("model","target",true)]),
            plugin("last",&last,&[("model","target",true)]),
        ];
        let captured=ProbeInput::capture(&snapshot,"target");
        // Mutation after capture cannot alter even selected credential config.
        snapshot.module_config.get_mut("model").unwrap().insert("target".into(),serde_json::json!({"route":"changed"}));
        snapshot.plugins.clear();
        let entries=probe_provider_auth(captured,"target".into(),&discovery,cwd.clone());
        assert_eq!(entries.len(),1);
        let entry=&entries["target"];
        assert!(entry.authenticated && !entry.busy);
        assert_eq!(entry.connection.command,[last.clone()]);
        assert_eq!(entry.connection.auth.command,["last-auth"]);
        assert_eq!(entry.connection.credential_file.as_deref(),file.to_str());
        let records:Vec<Value>=std::fs::read_to_string(cwd.join("arguments")).unwrap().lines().map(|line|serde_json::from_str(line).unwrap()).collect();
        assert_eq!(records,vec![
            serde_json::json!(["first.py","first-auth","--auth-file",file,"--json","status"]),
            serde_json::json!(["first.py","first-auth","--auth-file",file,"--json","status"]),
            serde_json::json!(["last.py","last-auth","--auth-file",file,"--json","status"]),
        ]);
        // Missing/non-object config and invalid credential values must never
        // invoke status, even for a matching resolved executable/template.
        snapshot.plugins=vec![plugin("first",&first,&[("model","target",true)])];
        for invalid in [None,Some(Value::Null),Some(serde_json::json!({"route":"chosen","credentials":"relative"})),Some(serde_json::json!({"route":"chosen","credentials":1}))] {
            let model=snapshot.module_config.get_mut("model").unwrap();
            match invalid { Some(v)=>{model.insert("target".into(),v);},None=>{model.remove("target");} }
            assert!(probe_provider_auth(ProbeInput::capture(&snapshot,"target"),"target".into(),&discovery,cwd.clone()).is_empty());
        }
        assert_eq!(std::fs::read_to_string(cwd.join("arguments")).unwrap().lines().count(),3);
        let mut state=State::default();state.generation=7;
        assert!(state.accept_probe(7,entries));
        assert!(state.entries["target"].authenticated);
        let cancel=Arc::new(AtomicBool::new(false));
        let stale=Entry{connection:state.entries["target"].connection.clone(),authenticated:false,busy:false,cancel:cancel.clone()};
        assert!(!state.accept_probe(6,[("target".into(),stale)].into()));
        assert!(cancel.load(Ordering::Acquire));
        assert!(state.entries["target"].authenticated);
    }

    #[::core::prelude::v1::test]
    fn cancellation_never_starts_the_module() {
        let connection = Connection {
            command: vec!["/must-not-run".into()],
            auth: connections::Authentication {
                command: vec!["auth".into()],
                credential_file_key: "file".into(),
            },
            credential_file: None,
            cwd: PathBuf::from("/"),
        };
        assert!(
            run(&connection, "login", &AtomicBool::new(true))
                .unwrap_err()
                .to_string()
                .contains("отменён")
        );
    }
}
