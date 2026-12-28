use crate::config::AppSettings;
use crate::net::{NetClient, NetCommand, NetEvent};
use crate::watcher::SaveWatcher;
use chrono::Local;
use egui::{Color32, RichText, Rounding, Stroke, Vec2};
use ets2_core::{
    adjust_money_in_file, configure_ets2_config, default_ets2_dir, inspect_ets2_config,
    list_profiles, list_save_slots, read_money_from_file, restore_backup, ConfigStatus,
    ProfileInfo, SaveError, SaveSlotInfo,
};
use shared::{
    format_euros, normalize_player_name, normalize_room_code, ClientMessage, MemberInfo,
    ServerMessage, TransferRecord, TransferStatus, MAX_TRANSFER_AMOUNT,
};
use std::collections::HashSet;
use std::path::PathBuf;
use uuid::Uuid;

#[derive(Debug, Clone, PartialEq, Eq)]
enum ConnectionStatus {
    Disconnected,
    Connecting,
    Connected,
}

#[derive(Debug, Clone)]
struct Banner {
    kind: BannerKind,
    text: String,
    can_restore_backup: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BannerKind {
    Success,
    Info,
    Warning,
    Error,
}

pub struct Ets2BankApp {
    settings: AppSettings,
    net: NetClient,
    watcher: SaveWatcher,

    // ETS2 discovery state
    ets2_dir: Option<PathBuf>,
    config_status: Option<ConfigStatus>,
    profiles: Vec<ProfileInfo>,
    save_slots: Vec<SaveSlotInfo>,
    current_balance: Option<i64>,
    save_error: Option<String>,
    last_save_read_note: Option<String>,

    // Network & room state
    conn_status: ConnectionStatus,
    conn_detail: String,
    members: Vec<MemberInfo>,
    pending_incoming: Vec<TransferRecord>,
    history: Vec<TransferRecord>,

    // In-flight local transfer guards
    in_flight_send_id: Option<Uuid>,
    in_flight_claims: HashSet<Uuid>,

    // Send form inputs
    recipient_input: String,
    amount_input: String,
    note_input: String,

    // Prominent feedback banner
    banner: Option<Banner>,
}

impl Ets2BankApp {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        apply_custom_theme(&cc.egui_ctx);

        let settings = AppSettings::load();
        let net = NetClient::spawn(cc.egui_ctx.clone());
        let watcher = SaveWatcher::new();

        let mut app = Self {
            settings,
            net,
            watcher,
            ets2_dir: None,
            config_status: None,
            profiles: Vec::new(),
            save_slots: Vec::new(),
            current_balance: None,
            save_error: None,
            last_save_read_note: None,
            conn_status: ConnectionStatus::Disconnected,
            conn_detail: "Not connected".into(),
            members: Vec::new(),
            pending_incoming: Vec::new(),
            history: Vec::new(),
            in_flight_send_id: None,
            in_flight_claims: HashSet::new(),
            recipient_input: String::new(),
            amount_input: "50000".into(),
            note_input: String::new(),
            banner: None,
        };

        app.refresh_ets2_discovery(&cc.egui_ctx);
        app
    }

    fn resolve_ets2_dir(&self) -> Option<PathBuf> {
        if let Some(custom) = &self.settings.custom_ets2_dir {
            let p = PathBuf::from(custom);
            if p.is_dir() {
                return Some(p);
            }
        }
        default_ets2_dir()
    }

    fn selected_profile(&self) -> Option<&ProfileInfo> {
        let folder = self.settings.selected_profile_folder.as_deref()?;
        self.profiles.iter().find(|p| p.folder_name == folder)
    }

    fn selected_save_path(&self) -> Option<PathBuf> {
        let slot = self
            .save_slots
            .iter()
            .find(|s| s.slot_name == self.settings.selected_save_slot)
            .or_else(|| self.save_slots.first())?;
        Some(slot.game_sii_path.clone())
    }

    fn refresh_ets2_discovery(&mut self, ctx: &egui::Context) {
        self.ets2_dir = self.resolve_ets2_dir();
        self.profiles.clear();
        self.save_slots.clear();
        self.config_status = None;

        let Some(dir) = self.ets2_dir.clone() else {
            self.save_error = Some("Could not locate Euro Truck Simulator 2 folder. Click 'Browse' to select it.".into());
            return;
        };

        if !dir.is_dir() {
            self.save_error = Some(format!(
                "ETS2 folder not found at {}. Launch ETS2 once or click 'Browse'.",
                dir.display()
            ));
            return;
        }

        self.config_status = Some(inspect_ets2_config(&dir));
        self.profiles = list_profiles(&dir);

        // Select saved profile or fall back to most recently active profile.
        let profile_valid = self
            .settings
            .selected_profile_folder
            .as_deref()
            .map(|f| self.profiles.iter().any(|p| p.folder_name == f))
            .unwrap_or(false);

        if !profile_valid {
            self.settings.selected_profile_folder =
                self.profiles.first().map(|p| p.folder_name.clone());
        }

        // Auto-populate player name from ETS2 profile name if still empty.
        if self.settings.player_name.trim().is_empty() {
            if let Some(p) = self.selected_profile() {
                self.settings.player_name = p.display_name.clone();
            }
        }

        self.refresh_save_slots(ctx);
    }

    fn refresh_save_slots(&mut self, ctx: &egui::Context) {
        self.save_slots.clear();
        if let Some(profile) = self.selected_profile().cloned() {
            self.save_slots = list_save_slots(&profile.path);
            let slot_valid = self
                .save_slots
                .iter()
                .any(|s| s.slot_name == self.settings.selected_save_slot);
            if !slot_valid {
                if let Some(first) = self.save_slots.first() {
                    self.settings.selected_save_slot = first.slot_name.clone();
                }
            }
        }
        self.reload_balance(ctx, false);
    }

    fn reload_balance(&mut self, ctx: &egui::Context, notify_server: bool) {
        let Some(path) = self.selected_save_path() else {
            self.current_balance = None;
            self.save_error = Some("No save files found yet. Make a Quick Save in ETS2 first.".into());
            return;
        };

        self.watcher.watch_save_file(&path, ctx.clone());

        match read_money_from_file(&path) {
            Ok(bal) => {
                self.current_balance = Some(bal);
                self.save_error = None;
                self.last_save_read_note = Some(format!(
                    "Read at {}",
                    Local::now().format("%H:%M:%S")
                ));
                if notify_server && self.conn_status == ConnectionStatus::Connected {
                    self.net.send_cmd(NetCommand::Send(ClientMessage::BalanceUpdate {
                        current_balance: Some(bal),
                    }));
                }
            }
            Err(SaveError::NotPlainText(fmt)) => {
                self.current_balance = None;
                self.save_error = Some(format!(
                    "Save is {fmt:?} (not plain text). Click 'Configure ETS2' below, restart ETS2, and press Quick Save."
                ));
            }
            Err(err) => {
                self.current_balance = None;
                self.save_error = Some(err.to_string());
            }
        }
    }

    fn handle_connect_toggle(&mut self) {
        if self.conn_status != ConnectionStatus::Disconnected {
            self.net.send_cmd(NetCommand::Disconnect);
            self.conn_status = ConnectionStatus::Disconnected;
            self.conn_detail = "Disconnected".into();
            return;
        }

        let room = normalize_room_code(&self.settings.room_code);
        let player = normalize_player_name(&self.settings.player_name);
        let url = self.settings.server_url.trim().to_string();

        if url.is_empty() || room.is_empty() || player.is_empty() {
            self.set_banner(
                BannerKind::Warning,
                "Enter Server URL, Room Code, and Player Name before connecting.",
                false,
            );
            return;
        }

        self.settings.room_code = room.clone();
        self.settings.player_name = player.clone();
        self.settings.server_url = url.clone();
        self.settings.save();

        self.net.send_cmd(NetCommand::Connect {
            server_url: url,
            room_code: room,
            player_name: player,
            current_balance: self.current_balance,
        });
    }

    fn initiate_send(&mut self) {
        if self.conn_status != ConnectionStatus::Connected {
            self.set_banner(BannerKind::Warning, "Connect to a room before sending money.", false);
            return;
        }
        if self.in_flight_send_id.is_some() {
            self.set_banner(BannerKind::Info, "A transfer is already in progress...", false);
            return;
        }

        let Some(save_path) = self.selected_save_path() else {
            self.set_banner(BannerKind::Error, "No ETS2 save selected. Make a Quick Save first.", false);
            return;
        };

        let to_player = normalize_player_name(&self.recipient_input);
        if to_player.is_empty() {
            self.set_banner(BannerKind::Warning, "Choose or enter a friend's name.", false);
            return;
        }
        if to_player.eq_ignore_ascii_case(&self.settings.player_name) {
            self.set_banner(BannerKind::Warning, "You cannot send money to yourself.", false);
            return;
        }

        let clean_amount: String = self
            .amount_input
            .chars()
            .filter(|c| c.is_ascii_digit())
            .collect();
        let Ok(amount) = clean_amount.parse::<i64>() else {
            self.set_banner(BannerKind::Warning, "Enter a valid whole-Euro amount.", false);
            return;
        };
        if amount <= 0 || amount > MAX_TRANSFER_AMOUNT {
            self.set_banner(
                BannerKind::Warning,
                format!("Amount must be between €1 and {}.", format_euros(MAX_TRANSFER_AMOUNT)),
                false,
            );
            return;
        }

        // Verify fresh balance from disk right before initiating Phase 1.
        match read_money_from_file(&save_path) {
            Ok(bal) => {
                self.current_balance = Some(bal);
                if bal < amount {
                    self.set_banner(
                        BannerKind::Error,
                        format!(
                            "Insufficient funds: your save has {}, cannot send {}.",
                            format_euros(bal),
                            format_euros(amount)
                        ),
                        false,
                    );
                    return;
                }
            }
            Err(err) => {
                self.set_banner(BannerKind::Error, format!("Cannot read save: {err}"), false);
                return;
            }
        }

        let transfer_id = Uuid::new_v4();
        self.in_flight_send_id = Some(transfer_id);

        self.net.send_cmd(NetCommand::Send(ClientMessage::TransferInit {
            transfer_id,
            to_player,
            amount,
            note: self.note_input.trim().to_string(),
        }));
    }

    fn request_claim(&mut self, transfer_id: Uuid) {
        if self.conn_status != ConnectionStatus::Connected {
            return;
        }
        if self.in_flight_claims.contains(&transfer_id) {
            return;
        }
        let Some(save_path) = self.selected_save_path() else {
            self.set_banner(BannerKind::Error, "Select a valid ETS2 save before claiming.", false);
            return;
        };
        if let Err(err) = read_money_from_file(&save_path) {
            self.set_banner(
                BannerKind::Error,
                format!("Cannot claim until save is readable plain text: {err}"),
                false,
            );
            return;
        }

        self.in_flight_claims.insert(transfer_id);
        self.net
            .send_cmd(NetCommand::Send(ClientMessage::TransferClaimRequest {
                transfer_id,
            }));
    }

    fn process_net_events(&mut self, ctx: &egui::Context) {
        for ev in self.net.drain_events() {
            match ev {
                NetEvent::Connecting => {
                    self.conn_status = ConnectionStatus::Connecting;
                    self.conn_detail = "Connecting...".into();
                }
                NetEvent::Connected => {
                    self.conn_status = ConnectionStatus::Connected;
                    self.conn_detail = format!("Connected to {}", self.settings.room_code);
                }
                NetEvent::Disconnected(reason) => {
                    self.conn_status = ConnectionStatus::Disconnected;
                    self.conn_detail = reason;
                    self.in_flight_send_id = None;
                    self.in_flight_claims.clear();
                }
                NetEvent::Message(msg) => self.handle_server_message(msg, ctx),
            }
        }
    }

    fn handle_server_message(&mut self, msg: ServerMessage, ctx: &egui::Context) {
        match msg {
            ServerMessage::Pong => {}

            ServerMessage::RoomState {
                members,
                pending_incoming,
                history,
                ..
            } => {
                self.members = members;
                self.pending_incoming = pending_incoming;
                self.history = history;
                if !self.pending_incoming.is_empty() {
                    let total: i64 = self.pending_incoming.iter().map(|t| t.amount).sum();
                    self.set_banner(
                        BannerKind::Info,
                        format!(
                            "You have {} pending ({} transfer{}). Press Quick Save in ETS2, then click Claim!",
                            format_euros(total),
                            self.pending_incoming.len(),
                            if self.pending_incoming.len() == 1 { "" } else { "s" }
                        ),
                        false,
                    );
                }
            }

            ServerMessage::MembersUpdated { members } => {
                self.members = members;
            }

            ServerMessage::TransferApproved { transfer } => {
                // Phase 2: Server approved; now deduct from our local game.sii atomically.
                let Some(save_path) = self.selected_save_path() else {
                    self.in_flight_send_id = None;
                    self.net.send_cmd(NetCommand::Send(ClientMessage::TransferCancel {
                        transfer_id: transfer.id,
                        reason: "Save path missing".into(),
                    }));
                    return;
                };

                self.watcher.suppress_self_write();
                match adjust_money_in_file(&save_path, -transfer.amount, false) {
                    Ok((_old, new_bal, _backup)) => {
                        self.current_balance = Some(new_bal);
                        self.in_flight_send_id = None;
                        self.note_input.clear();

                        self.net.send_cmd(NetCommand::Send(ClientMessage::TransferFunded {
                            transfer_id: transfer.id,
                            new_sender_balance: Some(new_bal),
                        }));

                        let notice = format!(
                            "Sent {} to {}! Press Quick Load in ETS2 to update your in-game balance.",
                            format_euros(transfer.amount),
                            transfer.to_player
                        );
                        self.set_banner(BannerKind::Success, notice.clone(), true);
                        send_os_notification("ETS2 Bank — Money Sent", &notice);
                    }
                    Err(err) => {
                        self.in_flight_send_id = None;
                        self.net.send_cmd(NetCommand::Send(ClientMessage::TransferCancel {
                            transfer_id: transfer.id,
                            reason: err.to_string(),
                        }));
                        self.set_banner(
                            BannerKind::Error,
                            format!("Transfer cancelled (local save unchanged): {err}"),
                            false,
                        );
                    }
                }
            }

            ServerMessage::TransferIncoming { transfer } => {
                if !self.pending_incoming.iter().any(|t| t.id == transfer.id) {
                    self.pending_incoming.push(transfer.clone());
                }
                self.upsert_history(transfer.clone());

                let msg_text = format!(
                    "{} sent you {}! Press Quick Save in ETS2, then claim it.",
                    transfer.from_player,
                    format_euros(transfer.amount)
                );
                self.set_banner(BannerKind::Info, msg_text.clone(), false);
                send_os_notification("ETS2 Bank — Money Received!", &msg_text);
            }

            ServerMessage::TransferClaimAuthorized { transfer } => {
                self.in_flight_claims.remove(&transfer.id);
                self.pending_incoming.retain(|t| t.id != transfer.id);
                self.upsert_history(transfer.clone());

                let Some(save_path) = self.selected_save_path() else {
                    self.set_banner(
                        BannerKind::Error,
                        "Claim authorized, but save file path is missing!",
                        false,
                    );
                    return;
                };

                self.watcher.suppress_self_write();
                match adjust_money_in_file(&save_path, transfer.amount, true) {
                    Ok((_old, new_bal, _backup)) => {
                        self.current_balance = Some(new_bal);
                        self.net.send_cmd(NetCommand::Send(ClientMessage::BalanceUpdate {
                            current_balance: Some(new_bal),
                        }));
                        let msg_text = format!(
                            "Added {} from {} (new balance {}). Press Quick Load in ETS2 now!",
                            format_euros(transfer.amount),
                            transfer.from_player,
                            format_euros(new_bal)
                        );
                        self.set_banner(BannerKind::Success, msg_text.clone(), true);
                        send_os_notification("ETS2 Bank — Press Quick Load!", &msg_text);
                    }
                    Err(err) => {
                        self.set_banner(
                            BannerKind::Error,
                            format!(
                                "Server marked {} claimed, but writing game.sii failed: {err}",
                                format_euros(transfer.amount)
                            ),
                            false,
                        );
                    }
                }
                ctx.request_repaint();
            }

            ServerMessage::TransferUpdated { transfer } => {
                if transfer.status != TransferStatus::Pending {
                    self.pending_incoming.retain(|t| t.id != transfer.id);
                }
                self.upsert_history(transfer);
            }

            ServerMessage::Error {
                message,
                transfer_id,
            } => {
                if let Some(tid) = transfer_id {
                    if self.in_flight_send_id == Some(tid) {
                        self.in_flight_send_id = None;
                    }
                    self.in_flight_claims.remove(&tid);
                }
                self.set_banner(BannerKind::Error, message, false);
            }
        }
    }

    fn upsert_history(&mut self, transfer: TransferRecord) {
        if let Some(existing) = self.history.iter_mut().find(|t| t.id == transfer.id) {
            *existing = transfer;
        } else {
            self.history.insert(0, transfer);
            if self.history.len() > 50 {
                self.history.truncate(50);
            }
        }
    }

    fn set_banner(&mut self, kind: BannerKind, text: impl Into<String>, can_restore_backup: bool) {
        self.banner = Some(Banner {
            kind,
            text: text.into(),
            can_restore_backup,
        });
    }
}

impl eframe::App for Ets2BankApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        // 1. Drain network events
        self.process_net_events(ctx);

        // 2. Check for external Quick Saves from ETS2
        if self.watcher.poll_external_save() {
            self.reload_balance(ctx, true);
            if self.settings.auto_claim_on_quicksave
                && self.conn_status == ConnectionStatus::Connected
                && !self.pending_incoming.is_empty()
                && self.save_error.is_none()
            {
                let ids: Vec<Uuid> = self.pending_incoming.iter().map(|t| t.id).collect();
                for id in ids {
                    self.request_claim(id);
                }
            }
        }

        // Top Header Bar
        egui::TopBottomPanel::top("header_bar")
            .frame(
                egui::Frame::none()
                    .fill(Color32::from_rgb(17, 22, 31))
                    .inner_margin(egui::Margin::symmetric(18.0, 12.0)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new("ETS2 BANK")
                            .size(20.0)
                            .strong()
                            .color(Color32::from_rgb(245, 180, 65)),
                    );
                    ui.label(
                        RichText::new("Cross-Platform Convoy & Offline Money Transfer")
                            .size(12.5)
                            .color(Color32::from_rgb(148, 163, 184)),
                    );

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let (dot_color, label) = match self.conn_status {
                            ConnectionStatus::Connected => {
                                (Color32::from_rgb(34, 197, 94), self.conn_detail.as_str())
                            }
                            ConnectionStatus::Connecting => {
                                (Color32::from_rgb(250, 204, 21), "Connecting...")
                            }
                            ConnectionStatus::Disconnected => {
                                (Color32::from_rgb(148, 163, 184), "Offline")
                            }
                        };
                        egui::Frame::none()
                            .fill(Color32::from_rgb(28, 36, 50))
                            .rounding(Rounding::same(12.0))
                            .inner_margin(egui::Margin::symmetric(10.0, 4.0))
                            .show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    ui.label(RichText::new("●").color(dot_color).size(11.0));
                                    ui.label(RichText::new(label).size(12.0));
                                });
                            });
                    });
                });
            });

        // Main Content
        egui::CentralPanel::default()
            .frame(
                egui::Frame::none()
                    .fill(Color32::from_rgb(12, 16, 23))
                    .inner_margin(egui::Margin::same(16.0)),
            )
            .show(ctx, |ui| {
                // Action / Alert Banner
                if let Some(banner) = self.banner.clone() {
                    let (bg, border, fg) = match banner.kind {
                        BannerKind::Success => (
                            Color32::from_rgb(20, 48, 34),
                            Color32::from_rgb(34, 197, 94),
                            Color32::from_rgb(187, 247, 208),
                        ),
                        BannerKind::Info => (
                            Color32::from_rgb(23, 37, 64),
                            Color32::from_rgb(59, 130, 246),
                            Color32::from_rgb(191, 219, 254),
                        ),
                        BannerKind::Warning => (
                            Color32::from_rgb(56, 40, 16),
                            Color32::from_rgb(245, 158, 11),
                            Color32::from_rgb(254, 243, 199),
                        ),
                        BannerKind::Error => (
                            Color32::from_rgb(58, 22, 26),
                            Color32::from_rgb(239, 68, 68),
                            Color32::from_rgb(254, 202, 202),
                        ),
                    };

                    egui::Frame::none()
                        .fill(bg)
                        .stroke(Stroke::new(1.0_f32, border))
                        .rounding(Rounding::same(8.0))
                        .inner_margin(egui::Margin::symmetric(12.0, 9.0))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.label(RichText::new(&banner.text).color(fg).strong());
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        if ui.small_button("Dismiss").clicked() {
                                            self.banner = None;
                                        }
                                        if banner.can_restore_backup
                                            && ui.small_button("Undo Last Save Edit").clicked()
                                        {
                                            if let Some(p) = self.selected_save_path() {
                                                self.watcher.suppress_self_write();
                                                match restore_backup(&p) {
                                                    Ok(_) => {
                                                        self.reload_balance(ctx, true);
                                                        self.set_banner(
                                                            BannerKind::Info,
                                                            "Restored game.sii from backup.",
                                                            false,
                                                        );
                                                    }
                                                    Err(e) => {
                                                        self.set_banner(
                                                            BannerKind::Error,
                                                            format!("Backup restore failed: {e}"),
                                                            false,
                                                        );
                                                    }
                                                }
                                            }
                                        }
                                    },
                                );
                            });
                        });
                    ui.add_space(12.0);
                }

                // Two-column responsive layout
                ui.columns(2, |cols| {
                    // LEFT COLUMN: ETS2 Save + Room Connection
                    egui::ScrollArea::vertical()
                        .id_salt("left_col")
                        .show(&mut cols[0], |ui| {
                            self.render_ets2_save_card(ui, ctx);
                            ui.add_space(12.0);
                            self.render_room_card(ui);
                        });

                    // RIGHT COLUMN: Send Money + Pending Incoming + History
                    egui::ScrollArea::vertical()
                        .id_salt("right_col")
                        .show(&mut cols[1], |ui| {
                            self.render_send_card(ui);
                            ui.add_space(12.0);
                            self.render_pending_card(ui);
                            ui.add_space(12.0);
                            self.render_history_card(ui);
                        });
                });
            });
    }
}

impl Ets2BankApp {
    fn render_ets2_save_card(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        card_frame().show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new("ETS2 Profile & Save").size(15.0).strong());
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.small_button("Refresh").clicked() {
                        self.refresh_ets2_discovery(ctx);
                    }
                    if ui.small_button("Browse Folder...").clicked() {
                        if let Some(folder) = rfd::FileDialog::new().pick_folder() {
                            self.settings.custom_ets2_dir =
                                Some(folder.to_string_lossy().to_string());
                            self.settings.save();
                            self.refresh_ets2_discovery(ctx);
                        }
                    }
                });
            });
            ui.add_space(6.0);

            if let Some(dir) = &self.ets2_dir {
                ui.label(
                    RichText::new(dir.display().to_string())
                        .size(11.0)
                        .color(Color32::from_rgb(148, 163, 184)),
                );
            }

            // One-click ETS2 config.cfg setup status
            if let Some(cfg) = self.config_status.clone() {
                ui.add_space(6.0);
                if cfg.is_ready() {
                    ui.label(
                        RichText::new("✓ config.cfg ready (plain-text saves & Convoy Quick Load enabled)")
                            .size(12.0)
                            .color(Color32::from_rgb(74, 222, 128)),
                    );
                } else {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(
                            RichText::new("⚠ ETS2 config needs setup:")
                                .size(12.0)
                                .color(Color32::from_rgb(251, 191, 36)),
                        );
                        if ui.button("Configure ETS2 Automatically").clicked() {
                            if let Some(dir) = self.ets2_dir.clone() {
                                match configure_ets2_config(&dir) {
                                    Ok(rep) => {
                                        self.config_status = Some(inspect_ets2_config(&dir));
                                        let msg = if rep.changed {
                                            "Updated config.cfg (backup saved). Restart ETS2 and press Quick Save!"
                                        } else {
                                            "config.cfg is already configured."
                                        };
                                        self.set_banner(BannerKind::Success, msg, false);
                                    }
                                    Err(err) => {
                                        self.set_banner(
                                            BannerKind::Error,
                                            format!("Could not edit config.cfg: {err}"),
                                            false,
                                        );
                                    }
                                }
                            }
                        }
                    });
                }
            }

            ui.add_space(8.0);

            // Profile selector
            let selected_profile_label = self
                .selected_profile()
                .map(|p| {
                    if p.is_steam_cloud {
                        format!("{} (Steam Cloud!)", p.display_name)
                    } else {
                        p.display_name.clone()
                    }
                })
                .unwrap_or_else(|| "No profiles found".into());

            let mut profile_changed = false;
            ui.horizontal(|ui| {
                ui.label("Profile:");
                egui::ComboBox::from_id_salt("profile_select")
                    .selected_text(&selected_profile_label)
                    .width(220.0)
                    .show_ui(ui, |ui| {
                        for p in &self.profiles {
                            let label = if p.is_steam_cloud {
                                format!("{} (Steam Cloud)", p.display_name)
                            } else {
                                p.display_name.clone()
                            };
                            let is_sel = self.settings.selected_profile_folder.as_deref()
                                == Some(p.folder_name.as_str());
                            if ui.selectable_label(is_sel, label).clicked() {
                                self.settings.selected_profile_folder =
                                    Some(p.folder_name.clone());
                                if self.settings.player_name.trim().is_empty() {
                                    self.settings.player_name = p.display_name.clone();
                                }
                                self.settings.save();
                                profile_changed = true;
                            }
                        }
                    });
            });

            if profile_changed {
                self.refresh_save_slots(ctx);
            }

            if self
                .selected_profile()
                .map(|p| p.is_steam_cloud)
                .unwrap_or(false)
            {
                ui.label(
                    RichText::new(
                        "⚠ This profile uses Steam Cloud. Disable 'Use Steam Cloud' in ETS2 Edit Profile so Steam doesn't overwrite transfers.",
                    )
                    .size(11.5)
                    .color(Color32::from_rgb(251, 191, 36)),
                );
            }

            // Save slot selector
            let mut slot_changed = false;
            ui.horizontal(|ui| {
                ui.label("Save Slot:");
                egui::ComboBox::from_id_salt("slot_select")
                    .selected_text(&self.settings.selected_save_slot)
                    .width(180.0)
                    .show_ui(ui, |ui| {
                        for s in &self.save_slots {
                            let is_sel = self.settings.selected_save_slot == s.slot_name;
                            if ui.selectable_label(is_sel, &s.slot_name).clicked() {
                                self.settings.selected_save_slot = s.slot_name.clone();
                                self.settings.save();
                                slot_changed = true;
                            }
                        }
                    });
            });

            if slot_changed {
                self.reload_balance(ctx, true);
            }

            ui.add_space(10.0);

            // Balance display box
            egui::Frame::none()
                .fill(Color32::from_rgb(14, 19, 28))
                .stroke(Stroke::new(1.0_f32, Color32::from_rgb(38, 48, 66)))
                .rounding(Rounding::same(8.0))
                .inner_margin(egui::Margin::same(12.0))
                .show(ui, |ui| {
                    ui.label(
                        RichText::new("CURRENT SAVE BALANCE")
                            .size(10.5)
                            .color(Color32::from_rgb(148, 163, 184)),
                    );
                    if let Some(bal) = self.current_balance {
                        ui.label(
                            RichText::new(format_euros(bal))
                                .size(30.0)
                                .strong()
                                .color(Color32::from_rgb(245, 180, 65)),
                        );
                        if let Some(note) = &self.last_save_read_note {
                            ui.label(
                                RichText::new(format!(
                                    "{note} · Auto-watching for Quick Saves"
                                ))
                                .size(11.0)
                                .color(Color32::from_rgb(100, 116, 139)),
                            );
                        }
                    } else {
                        ui.label(
                            RichText::new("—")
                                .size(28.0)
                                .color(Color32::from_rgb(100, 116, 139)),
                        );
                    }

                    if let Some(err) = &self.save_error {
                        ui.add_space(4.0);
                        ui.label(
                            RichText::new(err)
                                .size(11.5)
                                .color(Color32::from_rgb(248, 113, 113)),
                        );
                    }
                });
        });
    }

    fn render_room_card(&mut self, ui: &mut egui::Ui) {
        card_frame().show(ui, |ui| {
            ui.label(RichText::new("Transfer Room").size(15.0).strong());
            ui.add_space(6.0);

            let editable = self.conn_status == ConnectionStatus::Disconnected;

            egui::Grid::new("room_grid")
                .num_columns(2)
                .spacing([8.0, 6.0])
                .show(ui, |ui| {
                    ui.label("Server URL:");
                    ui.add_enabled(
                        editable,
                        egui::TextEdit::singleline(&mut self.settings.server_url)
                            .desired_width(f32::INFINITY)
                            .hint_text("wss://your-server.fly.dev/ws"),
                    );
                    ui.end_row();

                    ui.label("Room Code:");
                    ui.add_enabled(
                        editable,
                        egui::TextEdit::singleline(&mut self.settings.room_code)
                            .desired_width(160.0)
                            .hint_text("CONVOY1"),
                    );
                    ui.end_row();

                    ui.label("Your Name:");
                    ui.add_enabled(
                        editable,
                        egui::TextEdit::singleline(&mut self.settings.player_name)
                            .desired_width(160.0)
                            .hint_text("Driver name"),
                    );
                    ui.end_row();
                });

            ui.add_space(8.0);
            let btn_text = if self.conn_status == ConnectionStatus::Disconnected {
                "Connect to Room"
            } else {
                "Disconnect"
            };
            if ui
                .add_sized([ui.available_width(), 32.0], egui::Button::new(btn_text))
                .clicked()
            {
                self.handle_connect_toggle();
            }

            if self.conn_status == ConnectionStatus::Disconnected
                && self.conn_detail != "Not connected"
                && self.conn_detail != "Disconnected"
            {
                ui.add_space(4.0);
                ui.label(
                    RichText::new(&self.conn_detail)
                        .size(11.5)
                        .color(Color32::from_rgb(248, 113, 113)),
                );
            }

            ui.add_space(10.0);
            ui.label(
                RichText::new(format!("Friends in Room ({})", self.members.len()))
                    .size(12.5)
                    .strong()
                    .color(Color32::from_rgb(203, 213, 225)),
            );
            ui.add_space(4.0);

            if self.members.is_empty() {
                ui.label(
                    RichText::new("Connect to see online & offline friends in your room.")
                        .size(11.5)
                        .color(Color32::from_rgb(100, 116, 139)),
                );
            } else {
                let members_snapshot = self.members.clone();
                for m in members_snapshot {
                    let is_self = m
                        .player_name
                        .eq_ignore_ascii_case(&self.settings.player_name);
                    ui.horizontal(|ui| {
                        let dot = if m.online {
                            Color32::from_rgb(34, 197, 94)
                        } else {
                            Color32::from_rgb(100, 116, 139)
                        };
                        ui.label(RichText::new("●").color(dot).size(10.0));
                        let name_label = if is_self {
                            format!("{} (You)", m.player_name)
                        } else {
                            m.player_name.clone()
                        };
                        ui.label(RichText::new(name_label).strong());

                        if let Some(b) = m.last_known_balance {
                            ui.label(
                                RichText::new(format_euros(b))
                                    .size(11.5)
                                    .color(Color32::from_rgb(148, 163, 184)),
                            );
                        }

                        if !is_self {
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if ui.small_button("Select").clicked() {
                                        self.recipient_input = m.player_name.clone();
                                    }
                                },
                            );
                        }
                    });
                }
            }
        });
    }

    fn render_send_card(&mut self, ui: &mut egui::Ui) {
        card_frame().show(ui, |ui| {
            ui.label(RichText::new("Send Money").size(15.0).strong());
            ui.label(
                RichText::new("Tip: Press Quick Save in ETS2 first, send money, then press Quick Load.")
                    .size(11.5)
                    .color(Color32::from_rgb(148, 163, 184)),
            );
            ui.add_space(8.0);

            egui::Grid::new("send_grid")
                .num_columns(2)
                .spacing([8.0, 6.0])
                .show(ui, |ui| {
                    ui.label("To Friend:");
                    ui.add(
                        egui::TextEdit::singleline(&mut self.recipient_input)
                            .desired_width(f32::INFINITY)
                            .hint_text("Pick from room or type name (works offline!)"),
                    );
                    ui.end_row();

                    ui.label("Amount (€):");
                    ui.add(
                        egui::TextEdit::singleline(&mut self.amount_input)
                            .desired_width(f32::INFINITY)
                            .hint_text("50000"),
                    );
                    ui.end_row();

                    ui.label("Note:");
                    ui.add(
                        egui::TextEdit::singleline(&mut self.note_input)
                            .desired_width(f32::INFINITY)
                            .hint_text("Optional (e.g. Truck loan, repair)"),
                    );
                    ui.end_row();
                });

            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new("Quick:")
                        .size(11.5)
                        .color(Color32::from_rgb(148, 163, 184)),
                );
                for (label, val) in [
                    ("€10k", 10_000),
                    ("€50k", 50_000),
                    ("€100k", 100_000),
                    ("€500k", 500_000),
                ] {
                    if ui.small_button(label).clicked() {
                        self.amount_input = val.to_string();
                    }
                }
            });

            ui.add_space(8.0);
            let can_send = self.conn_status == ConnectionStatus::Connected
                && self.current_balance.is_some()
                && self.in_flight_send_id.is_none();

            let send_btn = egui::Button::new(
                RichText::new("Send Money Now")
                    .strong()
                    .color(Color32::from_rgb(15, 23, 42)),
            )
            .fill(Color32::from_rgb(245, 180, 65));

            if ui
                .add_enabled(can_send, send_btn)
                .on_disabled_hover_text(
                    "Connect to a room and make sure a plain-text ETS2 save is loaded.",
                )
                .clicked()
            {
                self.initiate_send();
            }
        });
    }

    fn render_pending_card(&mut self, ui: &mut egui::Ui) {
        card_frame().show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(format!("Incoming Transfers ({})", self.pending_incoming.len()))
                        .size(15.0)
                        .strong(),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if self.pending_incoming.len() > 1 && ui.small_button("Claim All").clicked() {
                        let ids: Vec<Uuid> = self.pending_incoming.iter().map(|t| t.id).collect();
                        for id in ids {
                            self.request_claim(id);
                        }
                    }
                });
            });

            if ui
                .checkbox(
                    &mut self.settings.auto_claim_on_quicksave,
                    "Auto-claim incoming transfers whenever I press Quick Save",
                )
                .changed()
            {
                self.settings.save();
            }

            ui.add_space(6.0);

            if self.pending_incoming.is_empty() {
                ui.label(
                    RichText::new("No pending incoming transfers.")
                        .size(12.0)
                        .color(Color32::from_rgb(100, 116, 139)),
                );
            } else {
                let pending_list = self.pending_incoming.clone();
                for t in pending_list {
                    egui::Frame::none()
                        .fill(Color32::from_rgb(20, 32, 27))
                        .stroke(Stroke::new(1.0_f32, Color32::from_rgb(34, 197, 94)))
                        .rounding(Rounding::same(6.0))
                        .inner_margin(egui::Margin::same(8.0))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.vertical(|ui| {
                                    ui.label(
                                        RichText::new(format!(
                                            "+{} from {}",
                                            format_euros(t.amount),
                                            t.from_player
                                        ))
                                        .strong()
                                        .color(Color32::from_rgb(74, 222, 128)),
                                    );
                                    if !t.note.is_empty() {
                                        ui.label(
                                            RichText::new(&t.note)
                                                .size(11.5)
                                                .color(Color32::from_rgb(203, 213, 225)),
                                        );
                                    }
                                });
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        let claiming = self.in_flight_claims.contains(&t.id);
                                        if ui
                                            .add_enabled(
                                                !claiming && self.current_balance.is_some(),
                                                egui::Button::new(if claiming {
                                                    "Claiming..."
                                                } else {
                                                    "Claim"
                                                }),
                                            )
                                            .clicked()
                                        {
                                            self.request_claim(t.id);
                                        }
                                    },
                                );
                            });
                        });
                    ui.add_space(6.0);
                }
            }
        });
    }

    fn render_history_card(&mut self, ui: &mut egui::Ui) {
        card_frame().show(ui, |ui| {
            ui.label(RichText::new("Recent History").size(15.0).strong());
            ui.add_space(6.0);

            if self.history.is_empty() {
                ui.label(
                    RichText::new("Transfers you send or receive will appear here.")
                        .size(12.0)
                        .color(Color32::from_rgb(100, 116, 139)),
                );
                return;
            }

            for t in &self.history {
                let outgoing = t
                    .from_player
                    .eq_ignore_ascii_case(&self.settings.player_name);
                let (amount_str, amount_col, direction) = if outgoing {
                    (
                        format!("-{}", format_euros(t.amount)),
                        Color32::from_rgb(248, 113, 113),
                        format!("To {}", t.to_player),
                    )
                } else {
                    (
                        format!("+{}", format_euros(t.amount)),
                        Color32::from_rgb(74, 222, 128),
                        format!("From {}", t.from_player),
                    )
                };

                let status_text = match t.status {
                    TransferStatus::Pending => "Pending",
                    TransferStatus::Claimed => "Claimed",
                    TransferStatus::Cancelled => "Cancelled",
                    TransferStatus::Initiated => "Initiated",
                };

                ui.horizontal(|ui| {
                    ui.label(RichText::new(amount_str).strong().color(amount_col));
                    ui.label(direction);
                    if !t.note.is_empty() {
                        ui.label(
                            RichText::new(format!("· {}", t.note))
                                .size(11.5)
                                .color(Color32::from_rgb(148, 163, 184)),
                        );
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.label(
                            RichText::new(status_text)
                                .size(11.0)
                                .color(Color32::from_rgb(148, 163, 184)),
                        );
                    });
                });
                ui.separator();
            }
        });
    }
}

fn card_frame() -> egui::Frame {
    egui::Frame::none()
        .fill(Color32::from_rgb(20, 26, 37))
        .stroke(Stroke::new(1.0_f32, Color32::from_rgb(36, 46, 63)))
        .rounding(Rounding::same(10.0))
        .inner_margin(egui::Margin::same(14.0))
}

fn apply_custom_theme(ctx: &egui::Context) {
    let mut visuals = egui::Visuals::dark();
    visuals.window_rounding = Rounding::same(10.0);
    visuals.widgets.noninteractive.rounding = Rounding::same(6.0);
    visuals.widgets.inactive.rounding = Rounding::same(6.0);
    visuals.widgets.hovered.rounding = Rounding::same(6.0);
    visuals.widgets.active.rounding = Rounding::same(6.0);
    visuals.selection.bg_fill = Color32::from_rgb(245, 180, 65);
    visuals.selection.stroke = Stroke::new(1.0_f32, Color32::from_rgb(15, 23, 42));
    ctx.set_visuals(visuals);

    let mut style = (*ctx.style()).clone();
    style.spacing.item_spacing = Vec2::new(8.0, 6.0);
    ctx.set_style(style);
}

fn send_os_notification(summary: &str, body: &str) {
    let _ = notify_rust::Notification::new()
        .summary(summary)
        .body(body)
        .show();
}
