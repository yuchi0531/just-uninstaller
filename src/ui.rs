//! egui view. Dense, desktop-style list of installed programs.
//!
//! Contract: `App::new(&CreationContext)` + `eframe::App::ui`.

use crate::action::{self, Launch};
use crate::leftover::{self, Leftover};
use crate::model::{AppEntry, human_size};
use egui_extras::{Column, TableBuilder};
use std::sync::mpsc::{Receiver, TryRecvError};
use std::time::Duration;

const ROW_H: f32 = 20.0;

#[derive(Clone, Copy, PartialEq, Eq)]
enum PendingKind {
    Uninstall,
    Silent,
    RemoveDirectory,
    RemoveRegistry,
}

#[derive(Clone, Copy)]
struct Pending {
    kind: PendingKind,
    /// Index into `App::entries`.
    index: usize,
}

/// Which whole-entry force-removal action is awaiting its second click.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ForceKind {
    UninstallInfo,
    ProgramFolder,
}

/// State of the 「強制削除」 leftover dialog.
struct LeftoverDialog {
    /// Index into `App::entries`.
    index: usize,
    items: Vec<Leftover>,
    /// Parallel to `items`.
    checked: Vec<bool>,
    scanning: bool,
    error: Option<String>,
    /// Inline "are you sure?" state for 「選択項目を削除」.
    confirming: bool,
    /// Inline "are you sure?" state for the whole-entry buttons.
    force_confirm: Option<ForceKind>,
}

impl LeftoverDialog {
    fn new(index: usize) -> Self {
        Self {
            index,
            items: Vec::new(),
            checked: Vec::new(),
            scanning: true,
            error: None,
            confirming: false,
            force_confirm: None,
        }
    }

    fn checked_count(&self) -> usize {
        self.checked.iter().filter(|c| **c).count()
    }
}

pub struct App {
    entries: Vec<AppEntry>,
    /// Indices into `entries` passing the current filter, in display order.
    visible: Vec<usize>,
    filter: String,
    /// Index into `entries` (never into `visible`).
    selected: Option<usize>,
    pending: Option<Pending>,
    /// `(message, is_error)`
    status: Option<(String, bool)>,
    /// Background leftover scan in flight, if any.
    leftover_scan: Option<Receiver<Vec<Leftover>>>,
    leftover: Option<LeftoverDialog>,
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        crate::fonts::install_cjk_font(&cc.egui_ctx);
        cc.egui_ctx.all_styles_mut(|s| {
            s.spacing.item_spacing = egui::vec2(6.0, 4.0);
            s.spacing.button_padding = egui::vec2(6.0, 2.0);
        });

        let entries = crate::scan::scan();
        let visible = (0..entries.len()).collect();
        Self {
            entries,
            visible,
            filter: String::new(),
            selected: None,
            pending: None,
            status: None,
            leftover_scan: None,
            leftover: None,
        }
    }

    fn refresh_visible(&mut self) {
        let needle = self.filter.trim().to_lowercase();
        self.visible = (0..self.entries.len())
            .filter(|&i| {
                let e = &self.entries[i];
                needle.is_empty()
                    || e.name.to_lowercase().contains(&needle)
                    || e.publisher.to_lowercase().contains(&needle)
            })
            .collect();
    }

    fn rescan(&mut self) {
        self.entries = crate::scan::scan();
        self.selected = None;
        self.refresh_visible();
        self.status = Some((format!("{} 件を読み込みました", self.entries.len()), false));
    }

    fn top_bar(&mut self, ui: &mut egui::Ui) {
        egui::Panel::top("top_bar").show(ui, |ui| {
            ui.spacing_mut().item_spacing = egui::vec2(6.0, 4.0);
            ui.horizontal(|ui| {
                let search = ui.add(
                    egui::TextEdit::singleline(&mut self.filter)
                        .hint_text("検索 / Filter")
                        .desired_width(260.0),
                );
                if search.changed() {
                    self.refresh_visible();
                }
                if ui.button("再読み込み").clicked() {
                    self.rescan();
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.small(format!("{} 件", self.visible.len()));
                });
            });
        });
    }

    fn bottom_bar(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        egui::Panel::bottom("action_bar").show(ui, |ui| {
            ui.spacing_mut().item_spacing = egui::vec2(6.0, 4.0);

            let sel = self.selected.filter(|&i| i < self.entries.len());
            let entry = sel.map(|i| &self.entries[i]);
            let name = entry.map_or("選択なし", |e| e.name.as_str());
            let has_uninstall = entry.is_some_and(AppEntry::has_uninstaller);
            let has_quiet = entry.is_some_and(|e| !e.quiet_uninstall.trim().is_empty());
            let has_dir = entry.is_some_and(|e| e.directory().is_some());

            let mut confirm = None;
            let mut open = false;
            let mut force = false;
            ui.horizontal(|ui| {
                ui.add(egui::Label::new(egui::RichText::new(name).strong()).truncate());
                ui.separator();
                let button = |ui: &mut egui::Ui, enabled: bool, label: &str| {
                    ui.add_enabled(enabled, egui::Button::new(label)).clicked()
                };
                if button(ui, has_uninstall, "アンインストール") {
                    confirm = Some(PendingKind::Uninstall);
                }
                if button(ui, has_quiet, "サイレント削除") {
                    confirm = Some(PendingKind::Silent);
                }
                if button(ui, has_dir, "フォルダーを開く") {
                    open = true;
                }
                if button(ui, sel.is_some(), "レジストリ削除") {
                    confirm = Some(PendingKind::RemoveRegistry);
                }
                if button(ui, has_dir, "フォルダー削除") {
                    confirm = Some(PendingKind::RemoveDirectory);
                }
                if button(ui, sel.is_some(), "強制削除…") {
                    force = true;
                }
            });

            ui.horizontal(|ui| match &self.status {
                Some((msg, true)) => {
                    ui.colored_label(ui.visuals().error_fg_color, msg);
                }
                Some((msg, false)) => {
                    ui.label(msg);
                }
                None => {
                    ui.small("行をクリックして選択してください。");
                }
            });

            if let (Some(kind), Some(index)) = (confirm, sel) {
                self.pending = Some(Pending { kind, index });
            }
            if open && let Some(index) = sel {
                self.status = Some(report(
                    action::open_location(&self.entries[index]),
                    "フォルダーを開きました",
                ));
            }
            if force && let Some(index) = sel {
                self.start_leftover_scan(index, ctx);
            }
        });
    }

    /// Open the leftover dialog and start scanning `entries[index]` off-thread.
    fn start_leftover_scan(&mut self, index: usize, ctx: &egui::Context) {
        let Some(entry) = self.entries.get(index).cloned() else {
            return;
        };
        self.leftover = Some(LeftoverDialog::new(index));

        let (tx, rx) = std::sync::mpsc::channel();
        let thread_ctx = ctx.clone();
        std::thread::spawn(move || {
            let items = leftover::scan(&entry);
            // The receiver may be gone if the app moved on; ignore that.
            let _ = tx.send(items);
            thread_ctx.request_repaint();
        });
        self.leftover_scan = Some(rx);
        // Draw the 「スキャン中…」 state immediately.
        ctx.request_repaint();
    }

    /// Poll the in-flight scan, if any. Never blocks.
    fn poll_leftover_scan(&mut self, ctx: &egui::Context) {
        let Some(rx) = self.leftover_scan.as_ref() else {
            return;
        };
        match rx.try_recv() {
            Ok(items) => {
                self.leftover_scan = None;
                if let Some(dialog) = self.leftover.as_mut() {
                    dialog.checked = vec![true; items.len()];
                    dialog.items = items;
                    dialog.scanning = false;
                }
            }
            Err(TryRecvError::Empty) => {
                // Keep ticking so the spinner animates and the result lands.
                ctx.request_repaint_after(Duration::from_millis(100));
            }
            Err(TryRecvError::Disconnected) => {
                self.leftover_scan = None;
                if let Some(dialog) = self.leftover.as_mut() {
                    dialog.scanning = false;
                    dialog.error = Some("残骸のスキャンに失敗しました".to_owned());
                }
            }
        }
    }

    fn table(&mut self, ui: &mut egui::Ui) {
        egui::CentralPanel::default().show(ui, |ui| {
            ui.horizontal(|ui| {
                if self.filter.trim().is_empty() {
                    ui.small(format!("全 {} 件", self.entries.len()));
                } else {
                    ui.small(format!(
                        "表示 {} / 全 {} 件",
                        self.visible.len(),
                        self.entries.len()
                    ));
                }
            });

            let (entries, visible, selected) = (&self.entries, &self.visible, self.selected);
            let mut new_selected = selected;
            let mut new_pending = None;

            TableBuilder::new(ui)
                .striped(true)
                .resizable(true)
                .sense(egui::Sense::click())
                .column(Column::remainder().at_least(180.0))
                .column(Column::exact(110.0))
                .column(Column::exact(220.0))
                .column(Column::exact(90.0))
                .column(Column::exact(112.0))
                .column(Column::exact(70.0))
                .header(18.0, |mut head| {
                    for label in [
                        "名前",
                        "バージョン",
                        "発行元",
                        "サイズ",
                        "インストール日",
                        "種類",
                    ] {
                        head.col(|ui| {
                            ui.strong(label);
                        });
                    }
                })
                .body(|body| {
                    body.rows(ROW_H, visible.len(), |mut row| {
                        let index = visible[row.index()];
                        let entry = &entries[index];
                        row.set_selected(selected == Some(index));

                        for text in [&entry.name, &entry.version, &entry.publisher] {
                            row.col(|ui| {
                                ui.add(egui::Label::new(text.as_str()).truncate());
                            });
                        }
                        row.col(|ui| {
                            let size = match entry.size_bytes {
                                Some(bytes) => human_size(bytes),
                                None => "—".to_owned(),
                            };
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    ui.label(size);
                                },
                            );
                        });
                        row.col(|ui| {
                            ui.add(egui::Label::new(entry.install_date_display()).truncate());
                        });
                        row.col(|ui| {
                            ui.label(entry.hive.label());
                        });

                        let response = row.response();
                        if response.clicked() {
                            new_selected = Some(index);
                        }
                        if response.double_clicked() {
                            new_pending = Some(Pending {
                                kind: PendingKind::Uninstall,
                                index,
                            });
                        }
                    });
                });

            self.selected = new_selected;
            if new_pending.is_some() {
                self.pending = new_pending;
            }
        });
    }

    fn dialog(&mut self, ctx: &egui::Context) {
        let Some(Pending { kind, index }) = self.pending else {
            return;
        };
        let Some(entry) = self.entries.get(index) else {
            self.pending = None;
            return;
        };

        let name = entry.name.clone();
        let target = entry
            .directory()
            .map_or_else(|| entry.key_path.clone(), str::to_owned);
        let (title, text) = match kind {
            PendingKind::Uninstall => ("アンインストール", "アンインストーラーを起動します。"),
            PendingKind::Silent => (
                "サイレント削除",
                "サイレントアンインストーラーを起動します。",
            ),
            PendingKind::RemoveDirectory => ("フォルダー削除", "次のフォルダーを削除します。"),
            PendingKind::RemoveRegistry => (
                "レジストリ削除",
                "一覧からこの項目を削除します（プログラム本体は残ります）。",
            ),
        };

        let mut answer = None;
        let response = egui::Modal::new(egui::Id::unique("confirm_dialog")).show(ctx, |ui| {
            ui.set_width(380.0);
            ui.strong(title);
            ui.add_space(4.0);
            ui.add(egui::Label::new(egui::RichText::new(name).strong()).truncate());
            ui.small(text);
            if matches!(
                kind,
                PendingKind::RemoveDirectory | PendingKind::RemoveRegistry
            ) {
                ui.add(egui::Label::new(egui::RichText::new(target).small()).truncate());
            }
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if ui.button("実行").clicked() {
                    answer = Some(true);
                }
                if ui.button("キャンセル").clicked() {
                    answer = Some(false);
                }
            });
        });

        match answer {
            Some(true) => {
                self.pending = None;
                self.apply(kind, index);
            }
            Some(false) => self.pending = None,
            None if response.should_close() => self.pending = None,
            None => {}
        }
    }

    /// 「強制削除」: leftover list + cleanup. Non-blocking; see `poll_leftover_scan`.
    fn leftover_dialog(&mut self, ctx: &egui::Context) {
        let Some(mut dialog) = self.leftover.take() else {
            return;
        };
        let entry_name = self
            .entries
            .get(dialog.index)
            .map_or_else(|| "（不明な項目）".to_owned(), |e| e.name.clone());
        let has_dir = self
            .entries
            .get(dialog.index)
            .is_some_and(|e| e.directory().is_some());

        let mut close = false;
        let mut delete_checked = false;
        let mut force = None;

        let response = egui::Modal::new(egui::Id::unique("leftover_dialog")).show(ctx, |ui| {
            ui.set_width(460.0);
            ui.strong("強制削除 / 残骸のクリーンアップ");
            ui.add(egui::Label::new(egui::RichText::new(&entry_name).strong()).truncate());
            ui.add_space(4.0);

            if let Some(err) = &dialog.error {
                ui.colored_label(ui.visuals().error_fg_color, err.as_str());
            }

            if dialog.scanning {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("残骸を検索中…");
                });
                if ui.button("キャンセル").clicked() {
                    close = true;
                }
            } else if dialog.items.is_empty() {
                if dialog.error.is_none() {
                    ui.small("残骸は見つかりませんでした");
                }
                let label = if dialog.error.is_some() {
                    "閉じる"
                } else {
                    "キャンセル"
                };
                if ui.button(label).clicked() {
                    close = true;
                }
            }

            if !dialog.items.is_empty() {
                egui::ScrollArea::vertical()
                    .max_height(280.0)
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        for i in 0..dialog.items.len() {
                            let (kind, label, size, target) = {
                                let item = &dialog.items[i];
                                (
                                    item.kind.label(),
                                    item.label.clone(),
                                    item.size,
                                    item.target.clone(),
                                )
                            };
                            ui.horizontal(|ui| {
                                ui.checkbox(&mut dialog.checked[i], "");
                                ui.label(format!("[{kind}]"));
                                ui.add(egui::Label::new(label).truncate());
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        if let Some(bytes) = size {
                                            ui.small(human_size(bytes));
                                        }
                                    },
                                );
                            });
                            ui.add(egui::Label::new(egui::RichText::new(target).small().weak()));
                        }
                    });
                ui.separator();
                let total = dialog.items.len();
                ui.small(format!(
                    "{} 件選択 / 全 {} 件",
                    dialog.checked_count(),
                    total
                ));

                if dialog.confirming {
                    ui.colored_label(
                        ui.visuals().warn_fg_color,
                        "本当に削除しますか？元に戻せません。",
                    );
                    ui.horizontal(|ui| {
                        if ui.button("実行").clicked() {
                            delete_checked = true;
                        }
                        if ui.button("戻る").clicked() {
                            dialog.confirming = false;
                        }
                    });
                } else {
                    ui.horizontal(|ui| {
                        let enabled = dialog.checked_count() > 0 && !dialog.scanning;
                        if ui
                            .add_enabled(enabled, egui::Button::new("選択項目を削除"))
                            .clicked()
                        {
                            dialog.confirming = true;
                        }
                        if ui.button("すべて選択 / 解除").clicked() {
                            let all = dialog.checked.iter().all(|c| *c);
                            dialog.checked.fill(!all);
                        }
                        if ui.button("キャンセル").clicked() {
                            close = true;
                        }
                    });
                }
            }

            // Whole-entry force removal (Geek parity): uninstall info / program folder.
            if !dialog.scanning {
                ui.separator();
            }
            if dialog.scanning {
                // Nothing to do until the scan lands.
            } else if let Some(kind) = dialog.force_confirm {
                let what = match kind {
                    ForceKind::UninstallInfo => "アンインストール情報をレジストリから削除します。",
                    ForceKind::ProgramFolder => "プログラムフォルダーを完全に削除します。",
                };
                ui.colored_label(
                    ui.visuals().warn_fg_color,
                    format!("{what}元に戻せません。"),
                );
                ui.horizontal(|ui| {
                    if ui.button("実行").clicked() {
                        force = Some(kind);
                    }
                    if ui.button("戻る").clicked() {
                        dialog.force_confirm = None;
                    }
                });
            } else {
                ui.horizontal(|ui| {
                    if ui.button("アンインストール情報を削除").clicked() {
                        dialog.force_confirm = Some(ForceKind::UninstallInfo);
                    }
                    if ui
                        .add_enabled(has_dir, egui::Button::new("プログラムフォルダーを削除"))
                        .clicked()
                    {
                        dialog.force_confirm = Some(ForceKind::ProgramFolder);
                    }
                });
            }
        });

        if delete_checked {
            self.delete_checked_leftovers(&mut dialog);
        }
        if let Some(kind) = force {
            dialog.force_confirm = None;
            if self.apply_force(&mut dialog, kind) {
                close = true;
            }
        }

        if close || response.should_close() {
            self.leftover = None;
            self.leftover_scan = None;
        } else {
            self.leftover = Some(dialog);
        }
    }

    /// Delete every checked leftover; keep failures listed and report in the status line.
    fn delete_checked_leftovers(&mut self, dialog: &mut LeftoverDialog) {
        let mut ok = 0usize;
        let mut fail = 0usize;
        let mut last_err = String::new();
        let mut items = Vec::new();
        let mut checked = Vec::new();

        for (item, sel) in std::mem::take(&mut dialog.items)
            .into_iter()
            .zip(std::mem::take(&mut dialog.checked))
        {
            if !sel {
                items.push(item);
                checked.push(false);
                continue;
            }
            match leftover::delete(&item) {
                Ok(_) => ok += 1,
                Err(err) => {
                    fail += 1;
                    last_err = err;
                    items.push(item);
                    checked.push(true);
                }
            }
        }

        dialog.items = items;
        dialog.checked = checked;
        dialog.confirming = false;
        dialog.error = None;

        self.status = Some(if fail == 0 {
            (format!("残骸 {ok} 件を削除しました"), false)
        } else if ok == 0 {
            (format!("残骸 {fail} 件失敗: {last_err}"), true)
        } else {
            (
                format!("残骸 {ok} 件を削除しました / {fail} 件失敗: {last_err}"),
                true,
            )
        });
    }

    /// Whole-entry force removal. Returns `true` when the dialog should close.
    fn apply_force(&mut self, dialog: &mut LeftoverDialog, kind: ForceKind) -> bool {
        let index = dialog.index;
        let Some(entry) = self.entries.get(index) else {
            return true;
        };

        match kind {
            ForceKind::UninstallInfo => match action::remove_registry_key(entry) {
                Ok(_) => {
                    self.entries.remove(index);
                    self.selected = None;
                    self.refresh_visible();
                    self.status = Some(("アンインストール情報を削除しました".to_owned(), false));
                    true
                }
                Err(err) => {
                    self.status = Some((err, true));
                    false
                }
            },
            ForceKind::ProgramFolder => {
                let status = match entry.directory() {
                    Some(dir) => match action::remove_directory(dir) {
                        Ok(freed) => (
                            format!(
                                "プログラムフォルダーを削除しました（{} 解放）",
                                human_size(freed)
                            ),
                            false,
                        ),
                        Err(err) => (err, true),
                    },
                    None => ("インストール先フォルダーが不明です".to_owned(), true),
                };
                self.status = Some(status);
                false
            }
        }
    }

    fn apply(&mut self, kind: PendingKind, index: usize) {
        let Some(entry) = self.entries.get(index) else {
            return;
        };

        let mut forget_entry = false;
        let status = match kind {
            PendingKind::Uninstall => report(
                action::run_uninstall(entry, Launch::Interactive(entry.uninstall_string.clone())),
                "アンインストーラーを起動しました（「再読み込み」で更新）",
            ),
            PendingKind::Silent => report(
                action::run_uninstall(entry, Launch::Quiet(entry.quiet_uninstall.clone())),
                "サイレントアンインストールを起動しました（「再読み込み」で更新）",
            ),
            PendingKind::RemoveDirectory => match entry.directory() {
                Some(dir) => match action::remove_directory(dir) {
                    Ok(freed) => (
                        format!("フォルダーを削除しました（{} 解放）", human_size(freed)),
                        false,
                    ),
                    Err(err) => (err, true),
                },
                None => ("インストール先フォルダーが不明です".to_owned(), true),
            },
            PendingKind::RemoveRegistry => match action::remove_registry_key(entry) {
                Ok(_) => {
                    forget_entry = true;
                    ("レジストリキーを削除しました".to_owned(), false)
                }
                Err(err) => (err, true),
            },
        };

        if forget_entry {
            self.entries.remove(index);
            self.selected = None;
            self.refresh_visible();
        }
        self.status = Some(status);
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.poll_leftover_scan(&ctx);
        self.top_bar(ui);
        self.bottom_bar(ui, &ctx);
        self.table(ui);
        self.dialog(&ctx);
        self.leftover_dialog(&ctx);
    }
}

fn report(result: Result<(), String>, ok: &str) -> (String, bool) {
    match result {
        Ok(()) => (ok.to_owned(), false),
        Err(err) => (err, true),
    }
}
