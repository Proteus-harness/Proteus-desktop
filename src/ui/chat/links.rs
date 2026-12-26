//! Resolve hrefs against the owning chat, never the process directory.
//! Hover is lexical only. Only an explicit click may inspect a file.
use super::Chat;
use gpui_kit::{App, ClickEvent, Context, MouseButton};
use std::path::{Path, PathBuf};
use url::Url;

const INVALID: &str = "Не удалось распознать ссылку";
const OUTSIDE: &str = "Файл находится за пределами проекта этого чата";
const UNAVAILABLE: &str = "Папка проекта для этого чата недоступна";
const MISSING: &str = "Файл не найден в проекте";

#[derive(Debug, PartialEq)]
enum Target {
    Open(Url),
    Reveal(PathBuf),
}

fn activates(event: &ClickEvent) -> bool {
    // Preserve TextView's normal selection, right-click and touch behavior.
    match event {
        ClickEvent::Mouse(click) => {
            matches!(click.up.button, MouseButton::Left | MouseButton::Middle)
        }
        ClickEvent::Keyboard(_) => true,
        ClickEvent::Touch(click) => !click.long_press,
    }
}

fn file_link(project: Option<&Path>, href: &str) -> Result<(Url, PathBuf), &'static str> {
    if href.is_empty()
        || href.starts_with(['?', '#'])
        || href.starts_with("//")
        || href.contains(['\\', '\0'])
        || href.chars().any(char::is_control)
    {
        return Err(INVALID);
    }
    let link = match project {
        Some(project) => Url::from_directory_path(project)
            .map_err(|_| UNAVAILABLE)?
            .join(href),
        None => Url::parse(href),
    }
    .map_err(|_| INVALID)?;
    if link.scheme() != "file" || link.host().is_some() {
        return Err(INVALID);
    }
    let path = link.to_file_path().map_err(|_| INVALID)?;
    Ok((link, path))
}

fn destination(project: Option<&Path>, href: &str) -> String {
    let Ok((link, path)) = file_link(project, href) else {
        // External URLs and unresolved hrefs are shown verbatim. Displaying
        // a scheme is not permission to open it.
        return href.to_owned();
    };
    let path = path.to_string_lossy();
    if path.chars().any(char::is_control) {
        return href.to_owned();
    }
    format!("{path}{}", &link[url::Position::AfterPath..])
}

fn local(project: &Path, href: &str, reveal: bool) -> Result<Target, &'static str> {
    let (link, path) = file_link(Some(project), href)?;
    let root = project.canonicalize().map_err(|_| UNAVAILABLE)?;
    // Resolve symlinks before checking both containment and the actual type.
    let file = path.canonicalize().map_err(|err| match err.kind() {
        std::io::ErrorKind::NotFound => MISSING,
        _ => "Не удалось открыть путь к файлу",
    })?;
    if !file.starts_with(&root) {
        return Err(OUTSIDE);
    }
    let metadata = file.metadata().map_err(|_| MISSING)?;
    if !metadata.is_file() && !metadata.is_dir() {
        return Err("Ссылка не ведёт на обычный файл или папку");
    }
    if reveal || (metadata.is_file() && !document(&file, &metadata)) {
        return Ok(Target::Reveal(file));
    }
    let mut url = Url::from_file_path(file).map_err(|_| INVALID)?;
    url.set_query(link.query());
    url.set_fragment(link.fragment());
    Ok(Target::Open(url))
}

fn document(path: &Path, metadata: &std::fs::Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o111 != 0 {
            return false;
        }
    }
    // Never hand scripts, launchers or unknown binaries to a default handler.
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default();
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "html"
            | "htm"
            | "pdf"
            | "png"
            | "jpg"
            | "jpeg"
            | "gif"
            | "webp"
            | "svg"
            | "txt"
            | "md"
            | "log"
            | "rs"
            | "csv"
            | "json"
            | "jsonl"
            | "toml"
            | "yaml"
            | "yml"
            | "mp4"
            | "webm"
            | "mov"
            | "mp3"
            | "wav"
            | "ogg"
    )
}

impl Chat {
    fn link_project<'a>(&self, cx: &'a App) -> Option<&'a Path> {
        let workspace = self.workspace.upgrade()?.read(cx);
        workspace
            .known_project(Some(&self.session.key))
            .or_else(|| {
                let owner = crate::tabs::chat_key(&self.readonly_target()?.owner)?;
                workspace.known_project(Some(&owner))
            })
    }

    pub(in crate::ui) fn link_destination(&self, href: &str, cx: &App) -> String {
        destination(self.link_project(cx), href)
    }

    pub(in crate::ui) fn open_link(
        &mut self,
        href: &str,
        event: &ClickEvent,
        cx: &mut Context<Self>,
    ) {
        if !activates(event) {
            return;
        }
        if let Ok(url) = Url::parse(href) {
            match url.scheme() {
                "http" | "https" | "mailto" | "irc" | "ircs" | "xmpp" => return cx.open_url(href),
                "file" => (),
                _ => return self.show_notice(INVALID, cx),
            }
        }
        let session = self.session.key.clone();
        let Some(project) = self.link_project(cx).map(Path::to_owned) else {
            return self.show_notice(UNAVAILABLE, cx);
        };
        let reveal = event.modifiers().control;
        let href = href.to_owned();
        let target = cx
            .background_executor()
            .spawn(async move { local(&project, &href, reveal) });
        cx.spawn(async move |this, cx| {
            let target = target.await;
            let _ = this.update(cx, |chat, cx| {
                if chat.session.key != session {
                    return;
                }
                match target {
                    Ok(Target::Open(url)) => cx.open_url(url.as_str()),
                    Ok(Target::Reveal(file)) => cx.reveal_path(&file),
                    Err(message) => chat.show_notice(message, cx),
                }
            });
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn destination_decodes_files_without_requiring_them_to_exist() {
        let project = Some(Path::new("/missing/Мой проект #1"));
        assert_eq!(
            destination(project, "./build/../report/one%20two%23.pdf?view=1#page=2"),
            "/missing/Мой проект #1/report/one two#.pdf?view=1#page=2"
        );
        for href in ["/other/file%20name", "file:///other/file%20name"] {
            assert_eq!(destination(project, href), "/other/file name");
        }
        for href in [
            "https://example.org/a%20b?q=1&z=2#fragment",
            "http://example.org",
            "mailto:test@example.org",
            "custom:target",
            "file://remote/share",
            "#fragment",
            "line%0Abreak",
        ] {
            assert_eq!(destination(project, href), href);
        }
        assert_eq!(destination(None, "./relative.txt"), "./relative.txt");
    }

    #[test]
    fn child_destinations_use_the_owner_only_until_the_child_project_is_known() {
        use crate::ui::{chat::readonly, workspace::Workspace};
        use gpui_kit::AppContext as _;
        use proteus_contracts::app_protocol::AppSubagentSession;

        let mut app = ::gpui::TestAppContext::single();
        app.update(|cx| {
            gpui_kit::init(cx);
            crate::ui::prefs::init_in_memory(cx);
        });
        app.add_empty_window().update(|window, cx| {
            let workspace = cx.new(|cx| Workspace::test_empty(window, cx));
            let target = readonly::Target {
                owner: crate::tabs::chat(Path::new("/saved/owner")),
                parent: crate::tabs::chat(Path::new("/saved/parent")),
                child_thread_id: None,
                session: AppSubagentSession {
                    session_dir: "/saved/child".into(),
                    session_id: uuid::Uuid::from_u128(42),
                },
            };
            let chat = cx.new(|cx| {
                Chat::saved_subagent(
                    crate::api::Api::new("http://127.0.0.1:1", "fixture"),
                    workspace.downgrade(),
                    &target.id(),
                    target,
                    Some("completed".into()),
                    window,
                    cx,
                )
            });
            for (session, project) in [("/saved/owner", "/root"), ("/saved/child", "/child")] {
                workspace.update(cx, |workspace, _| {
                    workspace
                        .session_projects
                        .insert(session.into(), project.into());
                });
                assert_eq!(
                    chat.read(cx).link_destination("src/lib.rs", cx),
                    format!("{project}/src/lib.rs")
                );
            }
        });
    }

    #[test]
    fn report_links_resolve_against_the_project_and_keep_url_components() {
        let root = tempfile::tempdir().unwrap();
        let project = root.path().join("Мой проект #1");
        let folder = project.join("build/ocm-current/report");
        fs::create_dir_all(&folder).unwrap();
        for name in [
            "index.html",
            "Proteus-OCM-current.png",
            "aggregates.json",
            "Два слова #1.PNG",
        ] {
            let path = folder.join(name);
            fs::write(&path, b"fixture").unwrap();
            let url = Url::from_file_path(path.canonicalize().unwrap()).unwrap();
            assert_eq!(
                local(&project, url.path(), false),
                Ok(Target::Open(url.clone()))
            );
            assert_eq!(
                local(&project, url.as_str(), false),
                Ok(Target::Open(url.clone()))
            );
            let href = format!(
                "./build/ocm-current/report/{}",
                url.path_segments().unwrap().next_back().unwrap()
            );
            assert_eq!(local(&project, &href, false), Ok(Target::Open(url)));
            assert_eq!(
                local(&project, &href, true),
                Ok(Target::Reveal(path.canonicalize().unwrap()))
            );
        }
        let Target::Open(url) = local(
            &project,
            "build/ocm-current/report/index.html?one=2#chart",
            false,
        )
        .unwrap() else {
            panic!()
        };
        assert_eq!(url.query(), Some("one=2"));
        assert_eq!(url.fragment(), Some("chart"));
    }

    #[test]
    fn missing_and_external_files_are_not_opened_even_on_reveal() {
        let root = tempfile::tempdir().unwrap();
        let project = root.path().join("project");
        fs::create_dir(&project).unwrap();
        let outside = root.path().join("outside.txt");
        fs::write(&outside, "text").unwrap();
        for href in [
            "../outside.txt",
            "%2E%2E/outside.txt",
            outside.to_str().unwrap(),
        ] {
            for reveal in [true, false] {
                assert_eq!(local(&project, href, reveal), Err(OUTSIDE));
            }
        }
        for href in [
            "",
            "#anchor",
            "?x",
            "file://remote/x",
            "//share/doc",
            "data:text/plain,hello",
            "javascript:alert(1)",
        ] {
            assert_eq!(local(&project, href, false), Err(INVALID));
        }
        assert_eq!(local(&project, "missing.png", false), Err(MISSING));
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(outside, project.join("alias.png")).unwrap();
            assert_eq!(local(&project, "alias.png", false), Err(OUTSIDE));
        }
    }

    #[test]
    fn unknown_and_executable_files_are_only_revealed() {
        let root = tempfile::tempdir().unwrap();
        let project = root.path().canonicalize().unwrap();
        for file in ["script.sh", "launcher.desktop", "unknown"] {
            fs::write(project.join(file), "ignored").unwrap();
            assert_eq!(
                local(&project, file, false),
                Ok(Target::Reveal(project.join(file)))
            );
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let path = project.join("run.txt");
            fs::write(&path, "ignored").unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
            assert_eq!(local(&project, "run.txt", false), Ok(Target::Reveal(path)));
        }
    }
}
