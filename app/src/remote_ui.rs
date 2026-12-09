//! Окно «Подключения»: список серверов, настройки, проверка и подключение.

use std::io;
use std::sync::mpsc::{self, Receiver};

use egui::{Color32, RichText, Ui};
use egui_phosphor::regular as ic;
use strela_core::remote::{cred, Pool, Profile, Protocol};

use crate::theme;

/// Результат успешного подключения.
pub struct Opened {
    pub pool: Pool,
    pub start: String,
    pub title: String,
    /// Настройки после подключения (с запомненным отпечатком ключа SFTP).
    pub profile: Profile,
}

pub enum Event {
    None,
    Close,
    Opened(Box<Opened>),
}

pub struct ConnDialog {
    selected: Option<usize>,
    edit: Profile,
    password: String,
    remember: bool,
    status: Option<(String, bool)>,
    connecting: Option<Receiver<io::Result<Opened>>>,
    /// Только для скриншотов: пароль не читать из хранилища.
    demo: bool,
}

impl ConnDialog {
    pub fn new(profiles: &[Profile], select: Option<u64>) -> Self {
        let mut d = Self {
            selected: None,
            edit: Profile::default(),
            password: String::new(),
            remember: cred::available(),
            status: None,
            connecting: None,
            demo: false,
        };
        let idx = select
            .and_then(|id| profiles.iter().position(|p| p.id == id))
            .or(if profiles.is_empty() { None } else { Some(0) });
        if let Some(i) = idx {
            d.select(profiles, i);
        } else {
            d.new_profile();
        }
        d
    }

    pub fn demo(mut self) -> Self {
        self.demo = true;
        self.password = "••••••••".into();
        self
    }

    fn select(&mut self, profiles: &[Profile], i: usize) {
        self.selected = Some(i);
        self.edit = profiles[i].clone();
        self.password = if self.demo {
            String::new()
        } else {
            cred::load(self.edit.id).unwrap_or_default()
        };
        self.remember = !self.password.is_empty() || (cred::available() && self.edit.id == 0);
        self.status = None;
    }

    fn new_profile(&mut self) {
        self.selected = None;
        self.edit = Profile {
            protocol: Protocol::Sftp,
            port: Protocol::Sftp.default_port(),
            user: String::new(),
            ..Profile::default()
        };
        self.password.clear();
        self.remember = cred::available();
        self.status = None;
    }

    /// Записывает правки в список и пароль в хранилище. false — поля заполнены неверно.
    fn save(&mut self, profiles: &mut Vec<Profile>, next_id: &mut u64) -> bool {
        if let Err(m) = self.edit.validate() {
            self.status = Some((m, true));
            return false;
        }
        self.edit.host = self.edit.host.trim().to_string();
        self.edit.user = self.edit.user.trim().to_string();
        if self.edit.id == 0 {
            self.edit.id = *next_id;
            *next_id += 1;
            profiles.push(self.edit.clone());
            self.selected = Some(profiles.len() - 1);
        } else if let Some(p) = profiles.iter_mut().find(|p| p.id == self.edit.id) {
            *p = self.edit.clone();
        } else {
            profiles.push(self.edit.clone());
            self.selected = Some(profiles.len() - 1);
        }
        if !self.demo {
            if self.remember && !self.password.is_empty() {
                if let Err(e) = cred::save(self.edit.id, &self.edit.user, &self.password) {
                    self.status = Some((format!("Пароль не сохранён: {e}"), true));
                }
            } else {
                cred::delete(self.edit.id);
            }
        }
        true
    }

    /// Подключиться без вопросов, если пароль уже сохранён (или он не нужен).
    pub fn connect_if_ready(&mut self, ctx: &egui::Context) {
        if self.edit.validate().is_ok() && (!self.password.is_empty() || self.edit.user == "anonymous") {
            self.start_connect(ctx);
        }
    }

    fn start_connect(&mut self, ctx: &egui::Context) {
        let profile = self.edit.clone();
        let password = self.password.clone();
        let (tx, rx) = mpsc::channel();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let pool = Pool::new(profile.clone(), password.clone());
            let mut sess = pool.take();
            let r = sess.open().map(|home| {
                let mut profile = profile;
                // Первое подключение по SFTP: запоминаем отпечаток ключа сервера.
                if profile.host_key.is_empty() {
                    if let Some(k) = sess.host_key.clone() {
                        profile.host_key = k;
                    }
                }
                let start = if profile.start_dir.trim().is_empty() {
                    home
                } else {
                    profile.start_dir.trim().to_string()
                };
                let title = profile.title();
                // Вернувшаяся в пул сессия тоже должна сверять ключ при переподключении.
                sess.profile.host_key = profile.host_key.clone();
                let pool = Pool::new(profile.clone(), password);
                pool.give(sess);
                Opened {
                    pool,
                    start,
                    title,
                    profile,
                }
            });
            let _ = tx.send(r);
            ctx.request_repaint();
        });
        self.connecting = Some(rx);
        self.status = None;
    }

    pub fn ui(&mut self, ui: &mut Ui, profiles: &mut Vec<Profile>, next_id: &mut u64) -> Event {
        let mut event = Event::None;
        if let Some(rx) = &self.connecting {
            match rx.try_recv() {
                Ok(Ok(o)) => {
                    self.connecting = None;
                    // Сохраняем отпечаток ключа в настройках.
                    if let Some(p) = profiles.iter_mut().find(|p| p.id == o.profile.id) {
                        p.host_key = o.profile.host_key.clone();
                    }
                    return Event::Opened(Box::new(o));
                }
                Ok(Err(e)) => {
                    self.connecting = None;
                    self.status = Some((e.to_string(), true));
                }
                Err(mpsc::TryRecvError::Empty) => {
                    ui.ctx().request_repaint_after(std::time::Duration::from_millis(100));
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.connecting = None;
                    self.status = Some(("Подключение прервано".into(), true));
                }
            }
        }
        let busy = self.connecting.is_some();
        crate::app::heading_pub(ui, ic::CLOUD, "Подключения: FTP, FTPS, SFTP", theme::accent());
        ui.horizontal_top(|ui| {
            // Список серверов.
            ui.vertical(|ui| {
                ui.set_width(190.0);
                ui.set_height(372.0);
                egui::ScrollArea::vertical()
                    .max_height(330.0)
                    .id_salt("conn-list")
                    .show(ui, |ui| {
                        let mut pick = None;
                        for (i, p) in profiles.iter().enumerate() {
                            let current = self.selected == Some(i);
                            let text = format!("{} · {}", p.protocol.scheme().to_uppercase(), p.title());
                            let r = ui.add_sized(
                                [ui.available_width(), 28.0],
                                egui::Button::new(RichText::new(text).color(if current {
                                    theme::text()
                                } else {
                                    theme::text_dim()
                                }))
                                .truncate()
                                .fill(if current {
                                    theme::surface_3()
                                } else {
                                    Color32::TRANSPARENT
                                })
                                .frame(true),
                            );
                            if r.clicked() && !busy {
                                pick = Some(i);
                            }
                        }
                        if let Some(i) = pick {
                            self.select(profiles, i);
                        }
                        if profiles.is_empty() {
                            ui.label(RichText::new("Пока нет сохранённых серверов").color(theme::text_faint()));
                        }
                    });
                if ui
                    .add_enabled(
                        !busy,
                        egui::Button::new(theme::icon_job(
                            ic::PLUS,
                            "Новое подключение",
                            13.5,
                            theme::text_dim(),
                            theme::text(),
                        )),
                    )
                    .clicked()
                {
                    self.new_profile();
                }
            });
            ui.add_space(8.0);
            ui.vertical(|ui| {
                ui.set_width(430.0);
                ui.add_enabled_ui(!busy, |ui| self.form(ui));
            });
        });

        // Состояние.
        ui.add_space(2.0);
        if busy {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(RichText::new("Подключаюсь…").color(theme::text_dim()));
            });
        } else if let Some((m, err)) = &self.status {
            ui.label(RichText::new(m).color(if *err { theme::danger() } else { theme::success() }));
        }

        ui.add_space(4.0);
        ui.horizontal(|ui| {
            let can_delete = self.selected.is_some() && !busy;
            if ui
                .add_enabled(
                    can_delete,
                    egui::Button::new(theme::icon_job(
                        ic::TRASH,
                        "Удалить",
                        13.5,
                        theme::danger(),
                        theme::text(),
                    )),
                )
                .clicked()
            {
                if let Some(i) = self.selected {
                    let id = profiles[i].id;
                    profiles.remove(i);
                    cred::delete(id);
                    if profiles.is_empty() {
                        self.new_profile();
                    } else {
                        let j = i.min(profiles.len() - 1);
                        self.select(profiles, j);
                    }
                }
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let connect = egui::Button::new(theme::icon_job(
                    ic::PLUGS_CONNECTED,
                    "Подключить",
                    13.5,
                    Color32::WHITE,
                    Color32::WHITE,
                ))
                .fill(theme::accent());
                if ui.add_enabled(!busy, connect).clicked() && self.save(profiles, next_id) {
                    self.start_connect(ui.ctx());
                }
                if ui.add_enabled(!busy, egui::Button::new("Сохранить")).clicked() && self.save(profiles, next_id)
                {
                    self.status = Some(("Сохранено".into(), false));
                }
                if ui.button(if busy { "Отмена" } else { "Закрыть" }).clicked() {
                    if busy {
                        self.connecting = None;
                    } else {
                        event = Event::Close;
                    }
                }
            });
        });
        event
    }

    fn form(&mut self, ui: &mut Ui) {
        let e = &mut self.edit;
        egui::Grid::new("conn-grid")
            .num_columns(2)
            .spacing([14.0, 8.0])
            .show(ui, |ui| {
                ui.label("Название");
                ui.add(
                    egui::TextEdit::singleline(&mut e.name)
                        .hint_text("Например, Сайт или NAS")
                        .desired_width(f32::INFINITY),
                );
                ui.end_row();

                ui.label("Протокол");
                ui.horizontal(|ui| {
                    for p in [Protocol::Sftp, Protocol::Ftps, Protocol::Ftp] {
                        if ui.radio(e.protocol == p, p.title()).clicked() && e.protocol != p {
                            // Порт по умолчанию следует за протоколом, пока его не меняли вручную.
                            if e.port == e.protocol.default_port() {
                                e.port = p.default_port();
                            }
                            e.protocol = p;
                        }
                    }
                });
                ui.end_row();

                ui.label("Адрес и порт");
                ui.horizontal(|ui| {
                    ui.add(
                        egui::TextEdit::singleline(&mut e.host)
                            .hint_text("example.com или 192.168.1.5")
                            .desired_width(260.0),
                    );
                    ui.add(egui::DragValue::new(&mut e.port).range(1..=65535));
                });
                ui.end_row();

                ui.label("Пользователь");
                ui.add(
                    egui::TextEdit::singleline(&mut e.user)
                        .hint_text("anonymous для открытых серверов")
                        .desired_width(f32::INFINITY),
                );
                ui.end_row();

                ui.label("Пароль");
                ui.add(
                    egui::TextEdit::singleline(&mut self.password)
                        .password(true)
                        .desired_width(f32::INFINITY),
                );
                ui.end_row();

                ui.label("");
                ui.add_enabled(
                    cred::available(),
                    egui::Checkbox::new(
                        &mut self.remember,
                        "Запомнить пароль в Windows (Диспетчер учётных данных)",
                    ),
                );
                ui.end_row();

                ui.label("Начальная папка");
                ui.add(
                    egui::TextEdit::singleline(&mut e.start_dir)
                        .hint_text("пусто — домашняя папка на сервере")
                        .desired_width(f32::INFINITY),
                );
                ui.end_row();

                ui.label("Соединений");
                ui.horizontal(|ui| {
                    ui.add(egui::DragValue::new(&mut e.connections).range(1..=16));
                    ui.label(RichText::new("параллельно при копировании").color(theme::text_faint()));
                    ui.add_space(8.0);
                    ui.label("Ожидание");
                    ui.add(egui::DragValue::new(&mut e.timeout_secs).range(3..=120).suffix(" с"));
                });
                ui.end_row();

                if e.protocol != Protocol::Sftp {
                    ui.label("");
                    ui.checkbox(&mut e.passive, "Пассивный режим (нужен за роутером и файрволом)");
                    ui.end_row();
                }
                if e.protocol == Protocol::Ftps {
                    ui.label("");
                    ui.checkbox(&mut e.trust_any_cert, "Доверять любому сертификату (небезопасно)");
                    ui.end_row();
                }
                if e.protocol == Protocol::Sftp {
                    ui.label("Ключ сервера");
                    ui.horizontal(|ui| {
                        if e.host_key.is_empty() {
                            ui.label(RichText::new("запомнится при первом подключении").color(theme::text_faint()));
                        } else {
                            ui.add(
                                egui::Label::new(
                                    RichText::new(&e.host_key)
                                        .monospace()
                                        .size(theme::fs(11.0))
                                        .color(theme::text_dim()),
                                )
                                .truncate(),
                            );
                            if ui
                                .small_button("Забыть")
                                .on_hover_text("Нужно, если администратор сменил ключ сервера")
                                .clicked()
                            {
                                e.host_key.clear();
                            }
                        }
                    });
                    ui.end_row();
                }
            });
    }
}
