use super::*;
use kraken::skill_library::{SkillLibrary, SkillPackage, SkillPackageId, SkillPackageInfo};

pub(super) fn open(controller: &Controller) {
    let Some(workspace) = controller
        .ivars()
        .0
        .borrow()
        .as_ref()
        .and_then(State::skill_library_workspace)
    else {
        return;
    };
    let mtm = controller.mtm();
    let library = match SkillLibrary::machine() {
        Ok(library) => library,
        Err(error) => {
            read_alert(mtm, "Skill Library", &error.to_string(), false).runModal();
            return;
        }
    };
    let project = workspace
        .file_name()
        .unwrap_or(workspace.as_os_str())
        .to_string_lossy();
    let mut message = format!("Choose a package to add to {project}.");
    loop {
        let packages = match library.list() {
            Ok(packages) => packages,
            Err(error) => {
                read_alert(mtm, "Skill Library", &error.to_string(), false).runModal();
                return;
            }
        };
        let alert = NSAlert::new(mtm);
        alert.setMessageText(&NSString::from_str("Skill Library"));
        alert.setInformativeText(&NSString::from_str(&message));
        let picker = NSPopUpButton::initWithFrame_pullsDown(
            NSPopUpButton::alloc(mtm),
            rect(0., 0., 395., 28.),
            false,
        );
        if packages.is_empty() {
            picker.addItemWithTitle(&NSString::from_str("No skill packages"));
            picker.setEnabled(false);
        }
        for package in &packages {
            let label = format!(
                "{} {} · {}",
                package.id.name,
                package.id.version,
                clean_label(&package.source)
            );
            picker.addItemWithTitle(&NSString::from_str(&label));
        }
        alert.setAccessoryView(Some(&picker));
        alert.addButtonWithTitle(&NSString::from_str("Close"));
        alert
            .addButtonWithTitle(&NSString::from_str("Add to Project"))
            .setEnabled(!packages.is_empty());
        alert.addButtonWithTitle(&NSString::from_str("Import Package…"));
        alert
            .addButtonWithTitle(&NSString::from_str("Export Package…"))
            .setEnabled(!packages.is_empty());
        alert.addButtonWithTitle(&NSString::from_str("Package Skill Folder…"));
        let action = alert.runModal() - NSAlertFirstButtonReturn;
        let selected = usize::try_from(picker.indexOfSelectedItem())
            .ok()
            .and_then(|index| packages.get(index));
        let result = match action {
            1 => {
                let Some(selected) = selected else { continue };
                match library.get(&selected.id) {
                    Ok(package) => {
                        controller.update(|state| state.add_skill_package(workspace, package));
                        return;
                    }
                    Err(error) => message = error.to_string(),
                }
                continue;
            }
            2 => file_picker(mtm, "Import Package", false).map(|path| {
                library
                    .install(&SkillPackage::read(&path)?)
                    .map(|info| format!("Imported {} {}.", info.id.name, info.id.version))
            }),
            3 => selected.and_then(|info| {
                export_path(mtm, &info.id).map(|path| {
                    library.get(&info.id)?.export(&path)?;
                    Ok(format!("Exported {} {}.", info.id.name, info.id.version))
                })
            }),
            4 => file_picker(mtm, "Select Skill Folder", true).and_then(|folder| {
                package_info(mtm, &folder).map(|info| {
                    let package = SkillPackage::pack(&folder, info)?;
                    library
                        .install(&package)
                        .map(|info| format!("Packaged {} {}.", info.id.name, info.id.version))
                })
            }),
            _ => return,
        };
        if let Some(result) = result {
            message = result.unwrap_or_else(|error| error.to_string());
        }
    }
}

fn clean_label(value: &str) -> String {
    value.chars().take(80).collect()
}

fn file_picker(mtm: MainThreadMarker, action: &str, directory: bool) -> Option<PathBuf> {
    let panel = NSOpenPanel::openPanel(mtm);
    panel.setCanChooseFiles(!directory);
    panel.setCanChooseDirectories(directory);
    panel.setAllowsMultipleSelection(false);
    panel.setPrompt(Some(&NSString::from_str(action)));
    if panel.runModal() != NSModalResponseOK {
        return None;
    }
    panel
        .URL()?
        .path()
        .map(|path| PathBuf::from(path.to_string()))
}

fn export_path(mtm: MainThreadMarker, id: &SkillPackageId) -> Option<PathBuf> {
    let panel = NSSavePanel::savePanel(mtm);
    panel.setNameFieldStringValue(&NSString::from_str(&format!(
        "{}@{}.krakenskill",
        id.name, id.version
    )));
    panel.setCanCreateDirectories(true);
    panel.setPrompt(Some(&NSString::from_str("Export")));
    if panel.runModal() != NSModalResponseOK {
        return None;
    }
    panel
        .URL()?
        .path()
        .map(|path| PathBuf::from(path.to_string()))
}

fn package_info(mtm: MainThreadMarker, folder: &Path) -> Option<SkillPackageInfo> {
    let alert = NSAlert::new(mtm);
    alert.setMessageText(&NSString::from_str("Package Skill Folder"));
    let content = NSView::initWithFrame(NSView::alloc(mtm), rect(0., 0., 368., 100.));
    let base = folder.file_name()?.to_string_lossy();
    let fields = [
        ("Name", base.as_ref()),
        ("Version", "1.0.0"),
        ("Source", base.as_ref()),
    ];
    let fields: Vec<_> = fields
        .into_iter()
        .enumerate()
        .map(|(index, (title, value))| {
            let y = 74. - 32. * index as f64;
            label(mtm, title, rect(0., y, 74., 22.), &content);
            let field = text_input(mtm, rect(76., y, 290., 24.));
            field.setStringValue(&NSString::from_str(value));
            content.addSubview(&field);
            field
        })
        .collect();
    alert.setAccessoryView(Some(&content));
    alert.addButtonWithTitle(&NSString::from_str("Package"));
    alert.addButtonWithTitle(&NSString::from_str("Cancel"));
    if alert.runModal() != NSAlertFirstButtonReturn {
        return None;
    }
    let text = |index: usize| fields[index].stringValue().to_string().trim().to_owned();
    Some(SkillPackageInfo {
        id: SkillPackageId {
            name: text(0),
            version: text(1),
        },
        source: text(2),
    })
}
