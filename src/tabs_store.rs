use crate::engine::{ATTACHMENT_LIMIT, INPUT_LIMIT, Prompt, TurnOptions};
use crate::projects::write_private;
use serde_json::{Value, json};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read};
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

const WORKSPACE_SIZE_LIMIT: usize = 16 * 1024 * 1024;
const FILE_SIZE_LIMIT: u64 = 64 * 1024 * 1024;

pub struct SavedTab {
    pub thread: Option<String>,
    pub takeover: Option<String>,
    pub parent: Option<String>,
    pub title: Option<String>,
    pub draft: Prompt,
    pub options: TurnOptions,
}

pub struct SavedTabs {
    pub selected: usize,
    pub tabs: Vec<SavedTab>,
}

pub fn load(file: &Path, workspace: &Path) -> Option<SavedTabs> {
    let document = read(file).ok()?;
    let value = workspace_view(&document, workspace.to_str()?)?;
    let tabs = value["tabs"]
        .as_array()?
        .iter()
        .map(|tab| {
            let text = tab["draft"]
                .as_str()
                .filter(|text| text.len() <= INPUT_LIMIT)
                .unwrap_or_default()
                .to_owned();
            let attachments = tab["attachments"]
                .as_array()
                .into_iter()
                .flatten()
                .take(ATTACHMENT_LIMIT)
                .filter_map(|path| path.as_str())
                .filter(|path| path.len() <= 2048)
                .map(PathBuf::from)
                .filter(|path| path.is_absolute())
                .collect();
            let string = |key: &str| {
                tab[key]
                    .as_str()
                    .filter(|value| value.len() <= 160 && !value.chars().any(char::is_control))
                    .map(str::to_owned)
            };
            SavedTab {
                thread: string("thread"),
                takeover: string("takeover").filter(|id| crate::claude_store::is_uuid(id)),
                parent: string("parent"),
                title: string("title"),
                draft: Prompt { text, attachments },
                options: TurnOptions {
                    model: string("model"),
                    effort: string("effort"),
                    service_tier: string("service_tier"),
                },
            }
        })
        .collect();
    let selected = value["selected"]
        .as_u64()
        .and_then(|index| usize::try_from(index).ok())
        .unwrap_or(0);
    Some(SavedTabs { selected, tabs })
}

pub fn save(file: &Path, workspace: &Path, tabs: &SavedTabs) -> io::Result<()> {
    let rows: Vec<_> = tabs
        .tabs
        .iter()
        .map(|tab| {
            json!({
                "thread":tab.thread,"takeover":tab.takeover,"parent":tab.parent,"title":tab.title,"draft":tab.draft.text,"attachments":tab.draft.attachments,
                "model":tab.options.model,"effort":tab.options.effort,"service_tier":tab.options.service_tier,
            })
        })
        .collect();
    let view = json!({"workspace":workspace,"selected":tabs.selected,"tabs":rows});
    if serde_json::to_vec(&view)?.len() > WORKSPACE_SIZE_LIMIT {
        return Err(io::Error::other("Saved tabs exceed the storage limit."));
    }
    if let Some(parent) = file
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        fs::create_dir_all(parent)?;
    }
    let lock = OpenOptions::new().write(true).create(true).truncate(false).mode(0o600)
        .open(file.with_extension("lock"))?;
    // Hold the lock until the combined project state is atomically replaced.
    if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX) } == -1 {
        return Err(io::Error::last_os_error());
    }
    let mut document = match read(file) {
        Ok(existing) => existing,
        Err(error) if error.kind() == io::ErrorKind::NotFound => Value::Null,
        Err(error) => return Err(error),
    };
    store_workspace(&mut document, view)?;
    write_private(file, &encode(&document)?)
}

fn read(file: &Path) -> io::Result<Value> {
    let mut bytes = Vec::new();
    File::open(file)?.take(FILE_SIZE_LIMIT + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > FILE_SIZE_LIMIT {
        return Err(io::Error::other("Saved tabs exceed the storage limit."));
    }
    Ok(serde_json::from_slice(&bytes)?)
}

pub(crate) fn workspace_view<'a>(document: &'a Value, workspace: &str) -> Option<&'a Value> {
    let view = if document["workspace"].as_str() == Some(workspace) {
        document
    } else {
        document.get("workspaces")?.get(workspace)?
    };
    (view["workspace"].as_str() == Some(workspace) && view["tabs"].is_array()).then_some(view)
}

pub(crate) fn store_workspace(document: &mut Value, mut view: Value) -> io::Result<()> {
    let workspace = view["workspace"].as_str().filter(|folder| Path::new(folder).is_absolute())
        .filter(|_| view["tabs"].is_array()).ok_or_else(|| io::Error::other("Invalid saved workspace."))?.to_owned();
    view.as_object_mut().expect("workspace fields").remove("workspaces");
    if document.is_null() {
        *document = view;
    } else if document["workspace"].as_str() == Some(&workspace) {
        if let Some(others) = document.get_mut("workspaces") {
            view["workspaces"] = others.take();
        }
        *document = view;
    } else {
        let entries = document.as_object_mut().ok_or_else(|| io::Error::other("Invalid saved tabs."))?
            .entry("workspaces").or_insert_with(|| json!({}));
        entries.as_object_mut().ok_or_else(|| io::Error::other("Invalid saved workspaces."))?
            .insert(workspace, view);
    }
    Ok(())
}

pub(crate) fn encode(document: &Value) -> io::Result<Vec<u8>> {
    let content = serde_json::to_vec(document)?;
    if content.len() as u64 > FILE_SIZE_LIMIT {
        return Err(io::Error::other("Saved tabs exceed the storage limit."));
    }
    Ok(content)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn saves_a_private_session_and_reopens_it_for_the_same_workspace() {
        let dir =
            std::env::temp_dir().join(format!("native-codex-tab-fixture-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let file = dir.join("tabs.json");
        let tabs = SavedTabs {
            selected: 11,
            tabs: (0..12)
                .map(|index| SavedTab {
                    thread: Some(format!("chat-{index}")),
                    takeover: None,
                    parent: (index == 11).then(|| "chat-0".into()),
                    title: Some(format!("Chat {index}")),
                    draft: Prompt {
                        text: "private draft".into(),
                        attachments: vec![dir.join("sample.png")],
                    },
                    options: TurnOptions {
                        model: Some("fixture-model".into()),
                        effort: None,
                        service_tier: (index == 11).then(|| "priority".into()),
                    },
                })
                .collect(),
        };
        save(&file, &dir, &tabs).unwrap();
        assert_eq!(file.metadata().unwrap().permissions().mode() & 0o777, 0o600);
        let loaded = load(&file, &dir).unwrap();
        assert_eq!(loaded.tabs.len(), 12);
        assert_eq!(loaded.selected, 11);
        assert_eq!(loaded.tabs[11].thread.as_deref(), Some("chat-11"));
        assert_eq!(loaded.tabs[11].parent.as_deref(), Some("chat-0"));
        assert_eq!(loaded.tabs[11].title.as_deref(), Some("Chat 11"));
        assert_eq!(loaded.tabs[11].options.service_tier.as_deref(), Some("priority"));
        assert!(loaded.tabs[0].options.service_tier.is_none());
        assert_eq!(loaded.tabs[0].draft.text, "private draft");
        assert_eq!(loaded.tabs[0].draft.attachments, [dir.join("sample.png")]);
        assert_eq!(
            loaded.tabs[0].options.model.as_deref(),
            Some("fixture-model")
        );
        assert!(load(&file, &dir.join("another-project")).is_none());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn simultaneous_project_saves_keep_legacy_and_other_project_drafts() {
        let dir = std::env::temp_dir().join(format!("kraken-project-drafts-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let file = dir.join("projects.tabs.json");
        let legacy = dir.join("legacy");
        let alpha = dir.join("alpha");
        let bravo = dir.join("bravo");
        fs::write(&file, serde_json::to_vec(&json!({
            "workspace": legacy, "selected": 0, "tabs": [{"thread":"legacy-chat","draft":"existing draft"}]
        })).unwrap()).unwrap();
        let tabs = |thread: &str, draft: &str| SavedTabs {
            selected: 0,
            tabs: vec![SavedTab {
                takeover: None,
                thread: Some(thread.into()), parent: None, title: None,
                draft: Prompt::from(draft), options: TurnOptions::default(),
            }],
        };
        let start = std::sync::Barrier::new(2);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                start.wait();
                save(&file, &alpha, &tabs("alpha-chat", "alpha draft")).unwrap();
            });
            start.wait();
            save(&file, &bravo, &tabs("bravo-chat", "bravo draft")).unwrap();
        });
        save(&file, &legacy, &tabs("legacy-chat", "updated legacy draft")).unwrap();
        assert_eq!(load(&file, &legacy).unwrap().tabs[0].draft.text, "updated legacy draft");
        assert_eq!(load(&file, &alpha).unwrap().tabs[0].draft.text, "alpha draft");
        assert_eq!(load(&file, &bravo).unwrap().tabs[0].draft.text, "bravo draft");
        assert!(load(&file, &dir.join("unrelated")).is_none());
        fs::remove_dir_all(&dir).unwrap();
    }
}
