//! Resetting some or all program data, plus backup and restore. The engine does the work; resets and restores
//! are recorded and performed on restart.

use std::collections::HashSet;
use std::path::PathBuf;
use std::rc::Rc;

use alptra_engine::lists::{data_maintenance, BackupManifest, DataMaintenance, DataPart, PendingMaintenance};
use gpui::{div, prelude::*, px, AnyElement, Context, Window};

use super::about::short_date_time;
use super::widgets::{self, DialogButton};
use super::{Dialog, DialogBody, DialogContent, SettingsEvent, SettingsView, BACKUP_GROUP};
use crate::app::ui::critical;
use crate::i18n::{f, t, t_owned};
use crate::theme::Palette;

pub struct MaintenanceState {
    /// Parts ticked for a backup; initially all that can be backed up.
    backup_parts: HashSet<DataPart>,
    /// Result of the last backup.
    backup_saying: Option<String>,
    saving: bool,
    /// Parts ticked in the open restore dialog.
    restore_parts: HashSet<DataPart>,
}

impl Default for MaintenanceState {
    fn default() -> Self {
        Self {
            backup_parts: data_maintenance::parts().iter().filter(|info| info.backed_up).map(|info| info.part).collect(),
            backup_saying: None,
            saving: false,
            restore_parts: HashSet::new(),
        }
    }
}

fn maintenance() -> DataMaintenance {
    DataMaintenance::default().with_log(|line| log::info!("{line}"))
}

/// Parts in the engine's order.
fn ordered(parts: &HashSet<DataPart>) -> Vec<DataPart> {
    DataPart::ALL.into_iter().filter(|part| parts.contains(part)).collect()
}

/// Default backup file name.
fn backup_name(now: &chrono::DateTime<chrono::Local>) -> String {
    format!("{}.zip", f("Alptra TV backup {0}", &[&now.format("%Y-%m-%d %H-%M")]))
}

/// Backups always end in .zip.
fn with_zip(path: PathBuf) -> PathBuf {
    let zip = path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("zip"));
    if zip {
        path
    } else {
        let mut name = path.into_os_string();
        name.push(".zip");
        PathBuf::from(name)
    }
}

#[cfg(windows)]
fn documents() -> PathBuf {
    use windows::Win32::System::Com::CoTaskMemFree;
    use windows::Win32::UI::Shell::{FOLDERID_Documents, SHGetKnownFolderPath, KF_FLAG_DEFAULT};
    // SAFETY: the returned string is read once and freed with the allocator that made it.
    let found = unsafe {
        SHGetKnownFolderPath(&FOLDERID_Documents, KF_FLAG_DEFAULT, None).ok().and_then(|path| {
            let text = path.to_string().ok();
            CoTaskMemFree(Some(path.0 as *const _));
            text
        })
    };
    found.map(PathBuf::from).unwrap_or_default()
}

#[cfg(not(windows))]
fn documents() -> PathBuf {
    PathBuf::new()
}

impl SettingsView {
    pub(super) fn enter_maintenance(&mut self, _: &mut Context<Self>) {
        self.maintenance.saving = false;
    }

    // --- reset ---

    pub(super) fn render_reset(&mut self, palette: &Palette, _: &mut Window, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut out = vec![widgets::note(
            t("Each part is reset on its own. The program starts again to do it; nothing else is touched, and recorded \
               files are never deleted."),
            palette,
        )
        .into_any_element()];
        let mut rows = Vec::new();
        for (index, info) in data_maintenance::parts().iter().enumerate() {
            let part = info.part;
            let button = widgets::button(("reset-part", index), t("Reset..."), true, palette, cx, move |view, _, cx| {
                view.ask_reset(vec![part], false, cx)
            });
            rows.push(widgets::item(widgets::label(t_owned(info.title), t_owned(info.description), palette), button).into_any_element());
        }
        out.push(widgets::group(Some(t("Parts").into()), None, rows, palette));

        let factory = widgets::button("reset-factory", t("Back to factory settings..."), true, palette, cx, |view, _, cx| {
            let parts = data_maintenance::parts().iter().map(|info| info.part).collect();
            view.ask_reset(parts, true, cx)
        })
        .text_color(critical(palette));
        let everything = widgets::item(
            widgets::label(
                t("Everything"),
                t("The program as it was first installed: every part above at once, the databases themselves removed, and the setup at the next start. Recorded files stay."),
                palette,
            ),
            factory,
        );
        out.push(widgets::group(Some(t("Factory settings").into()), None, vec![everything.into_any_element()], palette));
        out
    }

    fn ask_reset(&mut self, parts: Vec<DataPart>, factory: bool, cx: &mut Context<Self>) {
        let Some(&first) = parts.first() else { return };
        let what = if factory {
            t("Everything the program keeps is removed and it starts as newly installed, with the setup. Recorded \
               files stay.")
                .to_owned()
        } else {
            f("{0} is reset. The program starts again to do it.", &[&t_owned(data_maintenance::info(first).title)])
        };
        let text = format!("{what}\n\n{}", t("Take a backup first if any of it may be wanted again."));
        self.open_dialog(
            Dialog {
                title: if factory { t("Back to factory settings?") } else { t("Reset?") }.to_owned(),
                body: DialogBody::Text(text),
                primary: Some(if factory { t("Reset everything") } else { t("Reset") }.to_owned()),
                secondary: Some(t("Back up first...").to_owned()),
                close: Some(t("Cancel").to_owned()),
                default: DialogButton::Close,
                primary_enabled: true,
                width: 440.,
                answer: Rc::new(move |view, button, window, cx| match button {
                    DialogButton::Primary => {
                        let work = PendingMaintenance { kind: "reset".into(), parts: parts.clone(), factory, backup: None };
                        view.schedule_and_restart(work, None, cx);
                    }
                    DialogButton::Secondary => view.show_group(BACKUP_GROUP, window, cx),
                    DialogButton::Close => {}
                }),
            },
            cx,
        );
    }

    /// Records the work (first copying the backup next to the databases, if any) and asks the window to restart.
    fn schedule_and_restart(&mut self, work: PendingMaintenance, backup: Option<PathBuf>, cx: &mut Context<Self>) {
        self.work(
            cx,
            move || {
                let maintenance = maintenance();
                let mut work = work;
                if let Some(chosen) = backup {
                    // Kept until the next start has used it: the chosen file may be on a drive that is gone by then.
                    let kept = maintenance.folder().join("pending-restore.zip");
                    if let Err(e) = std::fs::copy(&chosen, &kept) {
                        log::warn!("restore: the backup could not be kept: {e}");
                        return false;
                    }
                    work.backup = Some(kept);
                }
                match maintenance.schedule(&work) {
                    Ok(()) => true,
                    Err(e) => {
                        log::warn!("maintenance could not be scheduled: {e}");
                        false
                    }
                }
            },
            |_, scheduled, cx| {
                if scheduled {
                    cx.emit(SettingsEvent::RestartRequested);
                }
            },
        );
    }

    // --- backup and restore ---

    pub(super) fn render_backup(&mut self, palette: &Palette, _: &mut Window, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut rows = vec![div()
            .pt(px(14.))
            .pb(px(4.))
            .child(widgets::line(
                t("A single file with the chosen parts, to keep, to move to another computer, or to hand someone a ready setup. The guide and the caches are not in it; they are read again."),
                palette,
            ))
            .into_any_element()];
        for (index, info) in data_maintenance::parts().iter().filter(|info| info.backed_up).enumerate() {
            let part = info.part;
            let checked = self.maintenance.backup_parts.contains(&part);
            let box_ = widgets::checkbox(("backup-part", index), checked, "", true, palette, cx, move |view, on, _, cx| {
                if on {
                    view.maintenance.backup_parts.insert(part);
                } else {
                    view.maintenance.backup_parts.remove(&part);
                }
                cx.notify();
            });
            rows.push(widgets::item(widgets::label(t_owned(info.title), t_owned(info.description), palette), box_).into_any_element());
        }
        let saying = self
            .maintenance
            .backup_saying
            .clone()
            .unwrap_or_else(|| t("Saved where you choose, as a .zip file.").to_owned());
        let save = widgets::accent_button("backup-save", t("Save a backup..."), !self.maintenance.saving, palette, cx, |view, _, cx| {
            view.save_backup(cx)
        });
        rows.push(widgets::item(widgets::label(t("Backup file"), saying, palette), save).into_any_element());
        let mut out = vec![widgets::group(Some(t("Back up").into()), None, rows, palette)];

        let choose = widgets::button("restore-choose", t("Choose a backup..."), true, palette, cx, |view, _, cx| {
            view.choose_backup(cx)
        });
        let rows = vec![
            div()
                .pt(px(14.))
                .pb(px(4.))
                .child(widgets::line(
                    t("Parts of a backup, or of a ready setup someone made, take the place of those here. Only what is chosen changes; the program starts again to do it."),
                    palette,
                ))
                .into_any_element(),
            widgets::item(
                widgets::label(t("Restore from a backup"), t("Choose the file, then which of its parts to bring back."), palette),
                choose,
            )
            .into_any_element(),
        ];
        out.push(widgets::group(Some(t("Restore").into()), None, rows, palette));
        out
    }

    fn save_backup(&mut self, cx: &mut Context<Self>) {
        if self.maintenance.backup_parts.is_empty() {
            self.maintenance.backup_saying = Some(t("Choose at least one part to back up.").to_owned());
            cx.notify();
            return;
        }
        let name = backup_name(&chrono::Local::now());
        let chosen = cx.prompt_for_new_path(&documents(), Some(&name));
        cx.spawn(async move |this, cx| {
            let path = match chosen.await {
                Ok(Ok(Some(path))) => with_zip(path),
                Ok(Err(e)) => {
                    log::warn!("backup picker failed: {e}");
                    return;
                }
                _ => return,
            };
            let _ = this.update(cx, |view, cx| view.write_backup(path, cx));
        })
        .detach();
    }

    fn write_backup(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        self.maintenance.saving = true;
        let parts = ordered(&self.maintenance.backup_parts);
        let shown = path.display().to_string();
        self.work(
            cx,
            move || maintenance().create_backup(&path, &parts),
            move |view, result, cx| {
                view.maintenance.saving = false;
                view.maintenance.backup_saying = Some(match result {
                    Ok(()) => f("Saved: {0}", &[&shown]),
                    Err(e) => {
                        log::warn!("backup failed: {e:#}");
                        t("The backup could not be saved.").to_owned()
                    }
                });
                cx.notify();
            },
        );
        cx.notify();
    }

    fn choose_backup(&mut self, cx: &mut Context<Self>) {
        let chosen = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: None,
        });
        cx.spawn(async move |this, cx| {
            let path = match chosen.await {
                Ok(Ok(Some(paths))) => paths.into_iter().next(),
                Ok(Err(e)) => {
                    log::warn!("restore picker failed: {e}");
                    None
                }
                _ => None,
            };
            if let Some(path) = path {
                let _ = this.update(cx, |view, cx| {
                    let read = path.clone();
                    view.work(cx, move || maintenance().read_backup(&read), move |view, manifest, cx| {
                        view.ask_restore(path, manifest, cx)
                    });
                });
            }
        })
        .detach();
    }

    fn ask_restore(&mut self, path: PathBuf, manifest: Option<BackupManifest>, cx: &mut Context<Self>) {
        if self.dialog.is_some() {
            return;
        }
        let Some(manifest) = manifest else {
            self.open_dialog(Dialog::tell(t("Restore"), t("This is not an Alptra TV backup.")), cx);
            return;
        };
        // Everything in the backup starts selected; only parts that are backed up can be unticked.
        self.maintenance.restore_parts = manifest.parts.iter().copied().collect();
        let made = f("Made {0}", &[&short_date_time(&manifest.created.with_timezone(&chrono::Local))]);
        let shown: Vec<DataPart> =
            manifest.parts.iter().copied().filter(|&part| data_maintenance::info(part).backed_up).collect();
        let content: DialogContent = Rc::new(move |view: &mut SettingsView, palette: &Palette, _: &mut Window, cx: &mut Context<SettingsView>| {
            let mut list = div()
                .flex()
                .flex_col()
                .gap(px(4.))
                .child(div().mb(px(8.)).text_size(px(14.)).text_color(palette.text_secondary).child(made.clone()));
            for (index, &part) in shown.iter().enumerate() {
                let info = data_maintenance::info(part);
                let checked = view.maintenance.restore_parts.contains(&part);
                list = list.child(
                    widgets::checkbox(("restore-part", index), checked, t_owned(info.title), true, palette, cx, move |view, on, _, cx| {
                        if on {
                            view.maintenance.restore_parts.insert(part);
                        } else {
                            view.maintenance.restore_parts.remove(&part);
                        }
                        cx.notify();
                    })
                    .tooltip(crate::app::ui::tip(t_owned(info.description), *palette)),
                );
            }
            list.child(
                div()
                    .mt(px(8.))
                    .text_size(px(14.))
                    .text_color(palette.text_secondary)
                    .child(t("What is chosen takes the place of the same here. The program starts again to do it.")),
            )
            .into_any_element()
        });
        self.open_dialog(
            Dialog {
                title: t("Restore from a backup").to_owned(),
                body: DialogBody::Custom(content),
                primary: Some(t("Restore").to_owned()),
                secondary: None,
                close: Some(t("Cancel").to_owned()),
                default: DialogButton::Primary,
                primary_enabled: true,
                width: 440.,
                answer: Rc::new(move |view, button, _, cx| {
                    let chosen = ordered(&std::mem::take(&mut view.maintenance.restore_parts));
                    if button != DialogButton::Primary || chosen.is_empty() {
                        return;
                    }
                    let work = PendingMaintenance::restore(chosen, PathBuf::new());
                    view.schedule_and_restart(work, Some(path.clone()), cx);
                }),
            },
            cx,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maintenance_backup_name_is_a_zip_with_the_time() {
        let at = chrono::Local::now();
        let name = backup_name(&at);
        assert!(name.ends_with(&format!("{}.zip", at.format("%Y-%m-%d %H-%M"))));
    }

    #[test]
    fn maintenance_with_zip_adds_the_extension_once() {
        assert_eq!(with_zip(PathBuf::from("a/b")), PathBuf::from("a/b.zip"));
        assert_eq!(with_zip(PathBuf::from("a/b.ZIP")), PathBuf::from("a/b.ZIP"));
    }

    #[test]
    fn maintenance_backs_up_every_backed_up_part_at_first() {
        let state = MaintenanceState::default();
        let expected = data_maintenance::parts().iter().filter(|info| info.backed_up).count();
        assert_eq!(state.backup_parts.len(), expected);
        assert_eq!(ordered(&state.backup_parts).len(), expected);
    }
}
