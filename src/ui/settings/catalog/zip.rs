//! Agent Plugins archive import uses the same file handling as extension ZIPs.

use std::path::{Path, PathBuf};

use anyhow::Context as _;
use gpui_kit::component::*;
use gpui_kit::*;

use super::super::{SettingsView, context::Profile};
use crate::catalog::install::ZipImport;

impl SettingsView {
    pub(in crate::ui::settings) fn choose_package_zip(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Установить ZIP".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = picked.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            let packages = this
                .update(cx, |this, cx| {
                    if this.catalogs.busy() || this.saving {
                        return None;
                    }
                    this.catalogs.operation = Some(super::Operation::Global);
                    cx.notify();
                    Some((
                        this.draft.addons.addons.plugins.clone(),
                        this.context.profile.clone(),
                    ))
                })
                .ok()
                .flatten();
            let Some((packages, profile)) = packages else {
                return;
            };
            let archive = path.clone();
            let result = cx
                .background_executor()
                .spawn(async move {
                    let cwd = import_workspace(
                        packages.iter().any(|package| package.path.is_relative()),
                        profile.as_ref(),
                    )?;
                    crate::catalog::install::import_zip(
                        &crate::catalog::Locations::local()?,
                        &archive,
                        packages,
                        cwd.as_deref(),
                    )
                })
                .await;
            let imported = match result {
                Ok(imported) => imported,
                Err(error) => {
                    this.update(cx, |this, cx| {
                        this.catalogs.operation = None;
                        this.show_feedback(format!("ZIP не установлен: {error:#}"), true, cx);
                        cx.notify();
                    })
                    .ok();
                    return;
                }
            };
            if imported.previous.is_some() {
                let answer =
                    cx.update(|window, cx| confirm_replacement(&imported, &path, window, cx));
                let replace = match answer {
                    Ok(answer) => answer.recv().await.unwrap_or(false),
                    Err(_) => false,
                };
                if !replace {
                    this.update(cx, |this, cx| {
                        this.catalogs.operation = None;
                        cx.notify();
                    })
                    .ok();
                    return;
                }
            }
            this.update(cx, |this, cx| {
                this.catalogs.operation = None;
                let mut result = Ok(());
                this.update_draft(cx, |draft| result = imported.connect(draft));
                match result {
                    Ok(()) => {
                        this.show_feedback("Пакет распакован · нажмите «Сохранить»", false, cx);
                    }
                    Err(error) => {
                        this.show_feedback(format!("ZIP не установлен: {error:#}"), true, cx)
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }
}

fn import_workspace(
    relative_packages: bool,
    profile: Option<&Profile>,
) -> anyhow::Result<Option<PathBuf>> {
    if !relative_packages {
        return Ok(None);
    }
    let profile = profile.context("Для относительных папок пакетов нужен открытый чат Proteus")?;
    // Resolving a path does not need remote provider discovery.
    Ok(Some(PathBuf::from(
        profile.api.local_config(&profile.dir)?.cwd,
    )))
}

/// Адаптировано из Zed: crates/workspace/src/workspace.rs (prepare_to_close).
/// Use the client's existing alert surface for the explicit replacement choice.
fn confirm_replacement(
    imported: &ZipImport,
    archive: &Path,
    window: &mut Window,
    cx: &mut App,
) -> async_channel::Receiver<bool> {
    let previous = imported.previous.as_ref().expect("replacement candidate");
    let title = format!("Заменить пакет «{}»?", imported.name);
    let detail = format!(
        "В профиле уже подключён пакет:\n{}\n\nЗаменить его пакетом из ZIP:\n{}",
        previous.path.display(),
        archive.display()
    );
    let (sender, receiver) = async_channel::bounded(1);
    window.open_alert_dialog(cx, move |alert, _, _| {
        let confirm = sender.clone();
        let closed = sender.clone();
        alert
            .title(title.clone())
            .description(detail.clone())
            .ok_text("Заменить")
            .show_cancel(true)
            .cancel_text("Отмена")
            .on_ok(move |_, _, _| {
                let _ = confirm.try_send(true);
                true
            })
            .on_close(move |_, _, _| {
                let _ = closed.try_send(false);
            })
    });
    receiver
}

#[cfg(test)]
mod tests {
    use super::{PathBuf, Profile, import_workspace};
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    use std::time::Duration;

    #[test]
    fn zip_import_uses_local_config_for_the_addressed_profile_only() {
        assert_eq!(import_workspace(false, None).unwrap(), None);
        assert!(import_workspace(true, None).is_err());

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            let mut reader = BufReader::new(&socket);
            let mut request = String::new();
            reader.read_line(&mut request).unwrap();
            assert!(
                request.starts_with("GET /config/local?session_dir="),
                "{request}"
            );
            assert!(request.contains("selected-chat"), "{request}");
            loop {
                let mut header = String::new();
                assert_ne!(reader.read_line(&mut header).unwrap(), 0);
                if header == "\r\n" {
                    break;
                }
            }
            let summary = proteus_contracts::app_protocol::config::ConfigSummary {
                cwd: "/fixture/actual-workspace".into(),
                ..Default::default()
            };
            let body = serde_json::to_string(&summary).unwrap();
            write!(socket, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
        });
        let profile = Profile {
            api: crate::api::Api::new(&origin, "fixture"),
            dir: PathBuf::from("/fixture/selected-chat"),
        };
        assert_eq!(
            import_workspace(true, Some(&profile)).unwrap(),
            Some(PathBuf::from("/fixture/actual-workspace"))
        );
        server.join().unwrap();
    }
}
