use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use iced::widget::{button, checkbox, column, container, mouse_area, row, scrollable, stack, svg, text, text_input, Space};
use iced::{time as iced_time, window, Element, Length, Padding, Point, Size, Subscription, Task, Theme};

use crate::core::job::{DownloadJob, JobStatus};
use crate::core::state;

const BG_MAIN: iced::Color = iced::Color::from_rgb(0.102, 0.102, 0.102);
const BG_TOOLBAR: iced::Color = iced::Color::from_rgb(0.173, 0.173, 0.173);
const BG_SIDEBAR: iced::Color = iced::Color::from_rgb(0.129, 0.129, 0.129);
const BG_TABLE: iced::Color = iced::Color::from_rgb(0.161, 0.161, 0.161);
const BG_HEADER: iced::Color = iced::Color::from_rgb(0.220, 0.220, 0.220);
const BG_ROW_ALT: iced::Color = iced::Color::from_rgb(0.180, 0.180, 0.180);
const BG_SELECTED: iced::Color = iced::Color::from_rgb(0.204, 0.271, 0.337);
const GRID: iced::Color = iced::Color::from_rgb(0.290, 0.290, 0.290);
const TXT: iced::Color = iced::Color::from_rgb(0.878, 0.878, 0.878);
const TXT_DIM: iced::Color = iced::Color::from_rgb(0.620, 0.620, 0.620);

const COL_SIZE: f32 = 155.0;
const COL_STATUS: f32 = 130.0;
const COL_BANDWIDTH: f32 = 110.0;
const COL_REMAINING: f32 = 135.0;
const COL_LAST_TRY: f32 = 150.0;
const ROW_H: f32 = 26.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SortCol {
    FileName,
    Size,
    Status,
    Bandwidth,
    Remaining,
    LastTry,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SortDir {
    Asc,
    Desc,
}

mod icon {
    use iced::widget::svg;

    macro_rules! icons {
        ($($name:ident),* $(,)?) => {
            $(
                pub fn $name() -> svg::Handle {
                    svg::Handle::from_memory(include_bytes!(concat!(
                        "../../assets/icons/",
                        stringify!($name),
                        ".svg"
                    )))
                }
            )*
        };
    }

    icons!(
        plus, play, stop, delete, clear, gear, globe, info, power, folder_all, folder_complete,
        folder_incomplete, chevron_down, chevron_up, chevron_right, video, audio, compressed,
        document, application, misc,
    );
}

fn icon_widget(handle: svg::Handle, size: f32) -> svg::Svg<'static> {
    svg(handle)
        .width(Length::Fixed(size))
        .height(Length::Fixed(size))
}

pub fn launch() -> iced::Result {
    iced::application("sdm — Download Manager", SdmApp::update, SdmApp::view)
        .window(window::Settings {
            size: Size::new(1040.0, 680.0),
            ..Default::default()
        })
        .subscription(SdmApp::subscription)
        .theme(|_| Theme::Dark)
        .run()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Category {
    Video,
    Audio,
    Compressed,
    Document,
    Application,
    Misc,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Filter {
    All,
    Category(Category),
    Complete,
    Incomplete,
}

struct SdmApp {
    jobs: Vec<DownloadJob>,
    selected_job: Option<u64>,
    filter: Filter,
    sort_col: SortCol,
    sort_dir: SortDir,
    speeds: HashMap<u64, (u64, Instant, f64)>,
    prev_status: HashMap<u64, JobStatus>,
    context_menu: Option<u64>,
    context_menu_anchor: Option<Point>,
    cursor: Point,
    last_click: Option<(u64, Instant)>,
    show_add_dialog: bool,
    add_url: String,
    add_output_path: String,
    add_segments: String,
    add_category: String,
    add_queue: String,
    show_settings_dialog: bool,
    set_max_concurrent: String,
    set_default_segments: String,
    set_speed_limit: String,
    set_download_dir: String,
    set_ask_download_dir: bool,
}

impl Default for SdmApp {
    fn default() -> Self {
        let registry = state::load_registry();
        let cfg = crate::core::config::load();
        let download_dir = crate::core::config::effective_download_dir(&cfg)
            .to_string_lossy()
            .into_owned();
        Self {
            jobs: registry.jobs,
            selected_job: None,
            filter: Filter::All,
            sort_col: SortCol::LastTry,
            sort_dir: SortDir::Desc,
            speeds: HashMap::new(),
            prev_status: HashMap::new(),
            context_menu: None,
            context_menu_anchor: None,
            cursor: Point::ORIGIN,
            last_click: None,
            show_add_dialog: false,
            add_url: String::new(),
            add_output_path: String::new(),
            add_segments: cfg.default_segments.to_string(),
            add_category: String::new(),
            add_queue: String::new(),
            show_settings_dialog: false,
            set_max_concurrent: cfg.max_concurrent_jobs.to_string(),
            set_default_segments: cfg.default_segments.to_string(),
            set_speed_limit: cfg.speed_limit_kb.to_string(),
            set_download_dir: download_dir,
            set_ask_download_dir: cfg.ask_download_dir,
        }
    }
}

#[derive(Debug, Clone)]
enum Message {
    Tick,
    ShowAddDialog,
    HideAddDialog,
    UrlChanged(String),
    OutputPathChanged(String),
    SegmentsChanged(String),
    CategoryChanged(String),
    QueueChanged(String),
    SubmitDownload,
    BrowseOutputPath,
    SelectJob(Option<u64>),
    SetFilter(Filter),
    ClearCompleted,
    ClearQueue,
    SetSort(SortCol),
    CursorMoved(Point),
    ShowContextMenu(u64),
    HideContextMenu,
    ContextResume,
    ContextStop,
    ContextDelete,
    ContextOpen,
    ContextOpenFolder,
    ShowSettingsDialog,
    HideSettingsDialog,
    SettingsMaxChanged(String),
    SettingsSegmentsChanged(String),
    SettingsSpeedChanged(String),
    SettingsDirChanged(String),
    SettingsAskDirToggled(bool),
    SettingsBrowse,
    SaveSettings,
    PauseJob(u64),
    ResumeJob(u64),
    CancelJob(u64),
    Quit,
}

fn classify(file_name: &str) -> Category {
    let ext = std::path::Path::new(file_name)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match ext.as_str() {
        "mp4" | "mkv" | "avi" | "mov" | "wmv" | "flv" | "webm" | "m4v" | "mpg" | "mpeg" | "ts" => {
            Category::Video
        }
        "mp3" | "flac" | "wav" | "aac" | "ogg" | "m4a" | "wma" | "opus" => Category::Audio,
        "zip" | "rar" | "7z" | "tar" | "gz" | "bz2" | "xz" | "zst" | "iso" => Category::Compressed,
        "pdf" | "doc" | "docx" | "xls" | "xlsx" | "ppt" | "pptx" | "txt" | "md" | "csv" | "epub" => {
            Category::Document
        }
        "exe" | "msi" | "app" | "apk" | "dmg" | "deb" | "rpm" | "bat" | "sh" | "dll" => {
            Category::Application
        }
        _ => Category::Misc,
    }
}

fn matches_filter(job: &DownloadJob, filter: Filter) -> bool {
    match filter {
        Filter::All => true,
        Filter::Category(c) => classify(&job.file_name) == c,
        Filter::Complete => job.status == JobStatus::Completed,
        Filter::Incomplete => job.status != JobStatus::Completed,
    }
}

impl SdmApp {
    fn update(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::Tick => {
                let registry = state::load_registry();
                let now = Instant::now();
                for job in &registry.jobs {
                    if job.status == JobStatus::Downloading {
                        let entry = self
                            .speeds
                            .entry(job.id)
                            .or_insert((job.downloaded_bytes, now, 0.0));
                        let dt = now.duration_since(entry.1).as_secs_f64();
                        if dt >= 0.5 {
                            let delta = job.downloaded_bytes.saturating_sub(entry.0);
                            let instant = delta as f64 / dt;
                            entry.2 = if entry.2 == 0.0 {
                                instant
                            } else {
                                entry.2 * 0.5 + instant * 0.5
                            };
                            entry.0 = job.downloaded_bytes;
                            entry.1 = now;
                        }
                    } else {
                        self.speeds.remove(&job.id);
                    }
                }

                // Completion notifications (was downloading, now completed).
                for job in &registry.jobs {
                    if let Some(JobStatus::Downloading) = self.prev_status.insert(job.id, job.status) {
                        if job.status == JobStatus::Completed {
                            notify_complete(&job.file_name);
                        }
                    }
                }

                self.jobs = registry.jobs;

                // Auto-start queued jobs when slots are free.
                let cfg = crate::core::config::load();
                let active = self
                    .jobs
                    .iter()
                    .filter(|j| j.status == JobStatus::Downloading)
                    .count();
                if active < cfg.max_concurrent_jobs
                    && self.jobs.iter().any(|j| j.status == JobStatus::Queued)
                {
                    std::thread::spawn(move || {
                        let _ = crate::cli::cmd_run_queue(&cfg);
                    });
                }
                Task::none()
            }
            Message::ShowAddDialog => {
                let cfg = crate::core::config::load();
                self.show_add_dialog = true;
                self.add_url = String::new();
                self.add_output_path = String::new();
                self.add_segments = cfg.default_segments.to_string();
                self.add_category = String::new();
                self.add_queue = String::new();
                Task::none()
            }
            Message::HideAddDialog => {
                self.show_add_dialog = false;
                Task::none()
            }
            Message::UrlChanged(url) => {
                self.add_url = url;
                Task::none()
            }
            Message::OutputPathChanged(path) => {
                self.add_output_path = path;
                Task::none()
            }
            Message::SegmentsChanged(segments) => {
                self.add_segments = segments;
                Task::none()
            }
            Message::CategoryChanged(category) => {
                self.add_category = category;
                Task::none()
            }
            Message::QueueChanged(queue) => {
                self.add_queue = queue;
                Task::none()
            }
            Message::BrowseOutputPath => {
                let initial_dir = if self.add_output_path.is_empty() {
                    crate::core::config::effective_download_dir(&crate::core::config::load())
                } else {
                    PathBuf::from(&self.add_output_path)
                };
                if let Some(path) = rfd::FileDialog::new()
                    .set_directory(initial_dir)
                    .pick_folder()
                {
                    self.add_output_path = path.to_string_lossy().into_owned();
                }
                Task::none()
            }
            Message::SubmitDownload => {
                if self.add_url.is_empty() {
                    return Task::none();
                }

                let url = self.add_url.clone();
                let cfg = crate::core::config::load();
                let mut output_path = (!self.add_output_path.is_empty())
                    .then(|| self.add_output_path.clone());

                if output_path.is_none() && cfg.ask_download_dir {
                    let initial_dir = crate::core::config::effective_download_dir(&cfg);
                    if let Some(path) = rfd::FileDialog::new()
                        .set_directory(initial_dir)
                        .pick_folder()
                    {
                        output_path = Some(path.to_string_lossy().into_owned());
                    } else {
                        return Task::none();
                    }
                }

                let segments = self
                    .add_segments
                    .parse::<u64>()
                    .unwrap_or(cfg.default_segments as u64)
                    .max(1);

                if let Err(e) = crate::cli::add_download_with_options(
                    &url,
                    output_path,
                    segments,
                    Some(self.add_category.clone()),
                    Some(self.add_queue.clone()),
                ) {
                    eprintln!("Failed to add download: {}", e);
                }

                self.show_add_dialog = false;
                Task::none()
            }
            Message::SelectJob(id) => {
                self.context_menu = None;
                self.context_menu_anchor = None;
                if let Some(job_id) = id {
                    let now = Instant::now();
                    let is_double_click = self
                        .last_click
                        .map(|(prev_id, t)| {
                            prev_id == job_id && now.duration_since(t).as_millis() < 500
                        })
                        .unwrap_or(false);
                    if is_double_click {
                        self.last_click = None;
                        if let Some(job) = self.jobs.iter().find(|j| j.id == job_id) {
                            if job.status == JobStatus::Completed {
                                let path = PathBuf::from(&job.dest_dir).join(&job.file_name);
                                open_in_shell(path.as_os_str());
                            }
                        }
                    } else {
                        self.last_click = Some((job_id, now));
                    }
                }
                self.selected_job = id;
                Task::none()
            }
            Message::SetFilter(filter) => {
                self.filter = filter;
                self.context_menu = None;
                self.context_menu_anchor = None;
                Task::none()
            }
            Message::SetSort(col) => {
                if self.sort_col == col {
                    self.sort_dir = if self.sort_dir == SortDir::Asc {
                        SortDir::Desc
                    } else {
                        SortDir::Asc
                    };
                } else {
                    self.sort_col = col;
                    self.sort_dir = SortDir::Desc;
                }
                Task::none()
            }
            Message::CursorMoved(p) => {
                self.cursor = p;
                Task::none()
            }
            Message::ShowContextMenu(id) => {
                self.context_menu = Some(id);
                // `cursor` is updated by the application's base mouse area.
                // Capture it here so the popup stays where it was opened.
                self.context_menu_anchor = Some(self.cursor);
                Task::none()
            }
            Message::HideContextMenu => {
                self.context_menu = None;
                self.context_menu_anchor = None;
                Task::none()
            }
            Message::ContextResume => {
                if let Some(id) = self.context_menu.take() {
                    self.context_menu_anchor = None;
                    return self.update(Message::ResumeJob(id));
                }
                Task::none()
            }
            Message::ContextStop => {
                if let Some(id) = self.context_menu.take() {
                    self.context_menu_anchor = None;
                    return self.update(Message::PauseJob(id));
                }
                Task::none()
            }
            Message::ContextDelete => {
                if let Some(id) = self.context_menu.take() {
                    self.context_menu_anchor = None;
                    return self.update(Message::CancelJob(id));
                }
                Task::none()
            }
            Message::ContextOpen => {
                if let Some(id) = self.context_menu.take() {
                    self.context_menu_anchor = None;
                    if let Some(job) = self.jobs.iter().find(|j| j.id == id) {
                        let path = PathBuf::from(&job.dest_dir).join(&job.file_name);
                        open_in_shell(path.as_os_str());
                    }
                }
                Task::none()
            }
            Message::ContextOpenFolder => {
                if let Some(id) = self.context_menu.take() {
                    self.context_menu_anchor = None;
                    if let Some(job) = self.jobs.iter().find(|j| j.id == id) {
                        let path = PathBuf::from(&job.dest_dir).join(&job.file_name);
                        reveal_in_explorer(&path);
                    }
                }
                Task::none()
            }
            Message::ShowSettingsDialog => {
                let cfg = crate::core::config::load();
                self.show_settings_dialog = true;
                self.set_max_concurrent = cfg.max_concurrent_jobs.to_string();
                self.set_default_segments = cfg.default_segments.to_string();
                self.set_speed_limit = cfg.speed_limit_kb.to_string();
                self.set_download_dir = cfg.default_download_dir.clone().unwrap_or_else(|| {
                    state::default_download_dir().to_string_lossy().into_owned()
                });
                self.set_ask_download_dir = cfg.ask_download_dir;
                Task::none()
            }
            Message::HideSettingsDialog => {
                self.show_settings_dialog = false;
                Task::none()
            }
            Message::SettingsMaxChanged(v) => {
                self.set_max_concurrent = v;
                Task::none()
            }
            Message::SettingsSegmentsChanged(v) => {
                self.set_default_segments = v;
                Task::none()
            }
            Message::SettingsSpeedChanged(v) => {
                self.set_speed_limit = v;
                Task::none()
            }
            Message::SettingsDirChanged(v) => {
                self.set_download_dir = v;
                Task::none()
            }
            Message::SettingsAskDirToggled(v) => {
                self.set_ask_download_dir = v;
                Task::none()
            }
            Message::SettingsBrowse => {
                if let Some(path) = rfd::FileDialog::new()
                    .set_directory(&self.set_download_dir)
                    .pick_folder()
                {
                    self.set_download_dir = path.to_string_lossy().into_owned();
                }
                Task::none()
            }
            Message::SaveSettings => {
                let current = crate::core::config::load();
                let cfg = crate::core::config::Config {
                    max_concurrent_jobs: self.set_max_concurrent.parse().unwrap_or(3).max(1),
                    default_segments: self.set_default_segments.parse().unwrap_or(8).max(1),
                    speed_limit_kb: self.set_speed_limit.parse().unwrap_or(0),
                    default_download_dir: if self.set_download_dir.is_empty() {
                        None
                    } else {
                        Some(self.set_download_dir.clone())
                    },
                    ask_download_dir: self.set_ask_download_dir,
                    categories: current.categories,
                    queues: current.queues,
                };
                if let Err(e) = crate::core::config::save(&cfg) {
                    eprintln!("Failed to save settings: {}", e);
                }
                self.show_settings_dialog = false;
                Task::none()
            }
            Message::ClearCompleted => {
                if self.selected_job.is_some_and(|id| {
                    self.jobs
                        .iter()
                        .any(|j| j.id == id && j.status == JobStatus::Completed)
                }) {
                    self.selected_job = None;
                }
                std::thread::spawn(|| {
                    if let Err(e) = crate::cli::cmd_clear_completed() {
                        eprintln!("Failed to clear completed downloads: {}", e);
                    }
                });
                Task::none()
            }
            Message::ClearQueue => {
                if self.selected_job.is_some_and(|id| {
                    self.jobs
                        .iter()
                        .any(|job| job.id == id && !matches!(job.status, JobStatus::Downloading | JobStatus::Paused))
                }) {
                    self.selected_job = None;
                }
                std::thread::spawn(|| {
                    if let Err(e) = crate::cli::cmd_clear_queue() {
                        eprintln!("Failed to clear inactive downloads: {e}");
                    }
                });
                Task::none()
            }
            Message::PauseJob(id) => {
                std::thread::spawn(move || {
                    let cfg = crate::core::config::load();
                    let url = state::load_registry()
                        .jobs
                        .iter()
                        .find(|j| j.id == id)
                        .map(|j| j.url.clone())
                        .unwrap_or_default();
                    if let Err(e) = crate::cli::cmd_pause(id, &url, &cfg) {
                        eprintln!("Failed to pause job {}: {}", id, e);
                    }
                });
                Task::none()
            }
            Message::ResumeJob(id) => {
                std::thread::spawn(move || {
                    let cfg = crate::core::config::load();
                    if let Err(e) = crate::cli::cmd_resume(id, &cfg) {
                        eprintln!("Failed to resume job {}: {}", id, e);
                    }
                });
                Task::none()
            }
            Message::CancelJob(id) => {
                if self.selected_job == Some(id) {
                    self.selected_job = None;
                }
                std::thread::spawn(move || {
                    if let Err(e) = crate::cli::cmd_cancel(id) {
                        eprintln!("Failed to cancel job {}: {}", id, e);
                    }
                });
                Task::none()
            }
            Message::Quit => iced::exit(),
        }
    }

    fn selected(&self) -> Option<&DownloadJob> {
        let id = self.selected_job?;
        self.jobs.iter().find(|j| j.id == id)
    }

    fn view(&self) -> Element<'_, Message> {
        let content = column![self.toolbar(), self.main_area()];

        let base = container(content)
            .width(Length::Fill)
            .height(Length::Fill)
            .style(|_| container::Style {
                background: Some(iced::Background::Color(BG_MAIN)),
                ..Default::default()
            });

        let mut root = stack![mouse_area(base).on_move(Message::CursorMoved)];

        if self.show_add_dialog {
            root = root
                .push(Self::backdrop(Message::HideAddDialog))
                .push(self.dialog_layer(self.add_dialog()));
        }
        if self.show_settings_dialog {
            root = root
                .push(Self::backdrop(Message::HideSettingsDialog))
                .push(self.dialog_layer(self.settings_dialog()));
        }
        if self.context_menu.is_some() {
            root = root.push(self.dismiss_layer());
        }
        if let Some(id) = self.context_menu {
            root = root.push(self.menu_layer(id));
        }
        root.into()
    }

    fn backdrop(msg: Message) -> Element<'static, Message> {
        button(
            container(Space::new(Length::Fill, Length::Fill))
                .width(Length::Fill)
                .height(Length::Fill),
        )
        .on_press(msg)
        .width(Length::Fill)
        .height(Length::Fill)
        .style(|_t, _s| button::Style {
            background: Some(iced::Background::Color(iced::Color::from_rgba(
                0.0, 0.0, 0.0, 0.45,
            ))),
            text_color: iced::Color::TRANSPARENT,
            border: iced::Border::default(),
            shadow: iced::Shadow::default(),
        })
        .into()
    }

    fn dialog_layer<'a>(&self, dialog: Element<'a, Message>) -> Element<'a, Message> {
        container(dialog)
            .width(Length::Fill)
            .height(Length::Fill)
            .align_x(iced::alignment::Horizontal::Center)
            .align_y(iced::alignment::Vertical::Center)
            .into()
    }

    fn dismiss_layer(&self) -> Element<'static, Message> {
        mouse_area(Space::new(Length::Fill, Length::Fill))
            .on_press(Message::HideContextMenu)
            .into()
    }

    fn menu_layer<'a>(&self, id: u64) -> Element<'a, Message> {
        let anchor = self.context_menu_anchor.unwrap_or(self.cursor);
        container(self.context_menu_widget(id))
            .width(Length::Fill)
            .height(Length::Fill)
            .padding(Padding {
                left: (anchor.x + 2.0).max(0.0),
                top: (anchor.y + 2.0).max(0.0),
                right: 0.0,
                bottom: 0.0,
            })
            .align_x(iced::alignment::Horizontal::Left)
            .align_y(iced::alignment::Vertical::Top)
            .into()
    }

    fn context_menu_widget<'a>(&self, id: u64) -> Element<'a, Message> {
        let job = self.jobs.iter().find(|j| j.id == id);
        let can_resume = job
            .map(|j| matches!(j.status, JobStatus::Paused | JobStatus::Failed))
            .unwrap_or(false);
        let can_stop = job
            .map(|j| matches!(j.status, JobStatus::Downloading | JobStatus::Queued))
            .unwrap_or(false);
        let completed = job.map(|j| j.status == JobStatus::Completed).unwrap_or(false);

        let items = column![
            Self::menu_item("Resume", can_resume, Message::ContextResume),
            Self::menu_item("Stop", can_stop, Message::ContextStop),
            Self::menu_item("Delete", job.is_some(), Message::ContextDelete),
            Self::menu_item("Open", completed, Message::ContextOpen),
            Self::menu_item("Open Folder", job.is_some(), Message::ContextOpenFolder),
        ]
        .spacing(1);

        container(items)
            .width(Length::Fixed(150.0))
            .padding(4)
            .style(|_| container::Style {
                background: Some(iced::Background::Color(iced::Color::from_rgb(
                    0.18, 0.18, 0.18,
                ))),
                border: iced::Border {
                    color: GRID,
                    width: 1.0,
                    radius: 4.0.into(),
                },
                shadow: iced::Shadow {
                    color: iced::Color::from_rgba(0.0, 0.0, 0.0, 0.5),
                    offset: iced::Vector::new(2.0, 2.0),
                    blur_radius: 6.0,
                },
                ..Default::default()
            })
            .into()
    }

    fn menu_item<'a>(label: &'a str, enabled: bool, msg: Message) -> Element<'a, Message> {
        let b = button(
            text(label).size(13).style(move |_| iced::widget::text::Style {
                color: Some(if enabled { TXT } else { TXT_DIM }),
            }),
        )
        .width(Length::Fill)
        .padding([5, 10])
        .style(|_t, status| button::Style {
            background: matches!(status, button::Status::Hovered | button::Status::Pressed)
                .then(|| iced::Background::Color(iced::Color::from_rgb(0.28, 0.28, 0.28))),
            text_color: TXT,
            border: iced::Border {
                radius: 3.0.into(),
                ..Default::default()
            },
            ..Default::default()
        });

        if enabled {
            b.on_press(msg)
        } else {
            b
        }
        .into()
    }

    fn tool_button<'a>(
        icon_handle: svg::Handle,
        label: &'a str,
        msg: Option<Message>,
    ) -> Element<'a, Message> {
        let enabled = msg.is_some();
        let color = if enabled { TXT } else { TXT_DIM };

        let content = column![
            svg(icon_handle)
                .width(Length::Fixed(22.0))
                .height(Length::Fixed(22.0))
                .style(move |_t, _s| svg::Style {
                    color: Some(color),
                }),
            text(label).size(11).style(move |_| iced::widget::text::Style {
                color: Some(color),
            }),
        ]
        .align_x(iced::alignment::Horizontal::Center)
        .spacing(1);

        let b = button(container(content).padding([3, 10])).style(|_t, status| {
            let hovered = matches!(
                status,
                button::Status::Hovered | button::Status::Pressed
            );
            button::Style {
                background: Some(iced::Background::Color(if hovered {
                    iced::Color::from_rgb(0.30, 0.30, 0.30)
                } else {
                    BG_TOOLBAR
                })),
                text_color: TXT,
                border: iced::Border {
                    color: if hovered { TXT_DIM } else { iced::Color::TRANSPARENT },
                    width: 1.0,
                    radius: 4.0.into(),
                },
                ..Default::default()
            }
        });

        if let Some(m) = msg {
            b.on_press(m)
        } else {
            b
        }
        .into()
    }

    fn toolbar(&self) -> Element<'_, Message> {
        let sel = self.selected();

        let resume_msg = sel.and_then(|j| {
            matches!(j.status, JobStatus::Paused | JobStatus::Failed)
                .then(|| Message::ResumeJob(j.id))
        });
        let stop_msg = sel
            .filter(|j| matches!(j.status, JobStatus::Downloading | JobStatus::Queued))
            .map(|j| Message::PauseJob(j.id));
        let delete_msg = sel.map(|j| Message::CancelJob(j.id));

        let left = row![
            Self::tool_button(icon::clear(), "Clear Completed", Some(Message::ClearCompleted)),
            Self::tool_button(icon::clear(), "Clear All", Some(Message::ClearQueue)),
            Self::tool_button(icon::plus(), "New URL", Some(Message::ShowAddDialog)),
            Self::tool_button(icon::play(), "Resume", resume_msg),
            Self::tool_button(icon::stop(), "Stop", stop_msg),
            Self::tool_button(icon::delete(), "Delete", delete_msg),
        ]
        .spacing(14);

        let right = row![
            Self::tool_button(icon::gear(), "Settings", Some(Message::ShowSettingsDialog)),
            Self::tool_button(icon::globe(), "Browsers", None),
            Self::tool_button(icon::info(), "About", None),
            Self::tool_button(icon::power(), "Quit", Some(Message::Quit)),
        ]
        .spacing(14);

        container(row![left, container(right).width(Length::Fill).align_x(iced::alignment::Horizontal::Right)])
            .width(Length::Fill)
            .padding([6, 10])
            .style(|_| container::Style {
                background: Some(iced::Background::Color(BG_TOOLBAR)),
                ..Default::default()
            })
            .into()
    }

    fn sidebar_item<'a>(
        &self,
        icon_handle: svg::Handle,
        chevron: Option<svg::Handle>,
        label: &'a str,
        indent: f32,
        filter: Filter,
    ) -> Element<'a, Message> {
        let selected = self.filter == filter;
        let chevron_widget: Element<'static, Message> = match chevron {
            Some(h) => icon_widget(h, 12.0).into(),
            None => Space::new(Length::Fixed(12.0), Length::Shrink).into(),
        };
        let content = row![
            chevron_widget,
            icon_widget(icon_handle, 15.0),
            text(label).size(13).style(move |_| iced::widget::text::Style {
                color: Some(if selected { iced::Color::WHITE } else { TXT }),
            }),
        ]
        .spacing(6);

        container(
            mouse_area(
                container(content)
                    .width(Length::Fill)
                    .padding([3, 6])
                    .padding(iced::padding::left(indent)),
            )
            .on_press(Message::SetFilter(filter)),
        )
        .width(Length::Fill)
        .style(move |_| {
            container::Style {
                background: selected.then(|| iced::Background::Color(iced::Color::from_rgb(0.23, 0.27, 0.32))),
                border: iced::Border {
                    radius: 3.0.into(),
                    ..Default::default()
                },
                ..Default::default()
            }
        })
        .into()
    }

    fn sidebar(&self) -> Element<'_, Message> {
        let items = column![
            self.sidebar_item(icon::folder_all(), Some(icon::chevron_down()), "All Downloads", 2.0, Filter::All),
            self.sidebar_item(icon::video(), None, "Video", 30.0, Filter::Category(Category::Video)),
            self.sidebar_item(icon::audio(), None, "Audio", 30.0, Filter::Category(Category::Audio)),
            self.sidebar_item(icon::compressed(), None, "Compressed", 30.0, Filter::Category(Category::Compressed)),
            self.sidebar_item(icon::document(), None, "Document", 30.0, Filter::Category(Category::Document)),
            self.sidebar_item(icon::application(), None, "Application", 30.0, Filter::Category(Category::Application)),
            self.sidebar_item(icon::misc(), None, "Misc", 30.0, Filter::Category(Category::Misc)),
            self.sidebar_item(icon::folder_complete(), Some(icon::chevron_right()), "Complete", 2.0, Filter::Complete),
            self.sidebar_item(icon::folder_incomplete(), Some(icon::chevron_right()), "Incomplete", 2.0, Filter::Incomplete),
        ]
        .spacing(1)
        .padding([8, 6]);

        container(scrollable(items))
            .width(Length::Fixed(160.0))
            .height(Length::Fill)
            .style(|_| container::Style {
                background: Some(iced::Background::Color(BG_SIDEBAR)),
                border: iced::Border {
                    color: GRID,
                    width: 1.0,
                    radius: 0.0.into(),
                },
                ..Default::default()
            })
            .into()
    }

    fn sort_header<'a>(
        label: &'a str,
        col: SortCol,
        width: Length,
        left: bool,
        active_col: SortCol,
        dir: SortDir,
    ) -> Element<'a, Message> {
        let arrow: Element<'static, Message> = if active_col == col {
            icon_widget(
                if dir == SortDir::Desc {
                    icon::chevron_down()
                } else {
                    icon::chevron_up()
                },
                10.0,
            )
            .into()
        } else {
            Space::new(Length::Fixed(10.0), Length::Fixed(0.0)).into()
        };

        let content = row![
            text(label).size(12).style(|_| iced::widget::text::Style {
                color: Some(TXT),
            }),
            arrow,
        ]
        .spacing(2)
        .align_y(iced::alignment::Vertical::Center);

        button(
            container(content)
                .width(width)
                .height(Length::Fixed(ROW_H))
                .padding([0, 6])
                .center_y(Length::Fixed(ROW_H))
                .align_x(if left {
                    iced::alignment::Horizontal::Left
                } else {
                    iced::alignment::Horizontal::Center
                }),
        )
        .on_press(Message::SetSort(col))
        .style(|_t, _s| button::Style {
            background: Some(iced::Background::Color(BG_HEADER)),
            text_color: TXT,
            border: iced::Border {
                color: GRID,
                width: 0.5,
                radius: 0.0.into(),
            },
            ..Default::default()
        })
        .into()
    }

    fn table_header(sort_col: SortCol, sort_dir: SortDir) -> Element<'static, Message> {
        row![
            Self::sort_header("File Name", SortCol::FileName, Length::Fill, true, sort_col, sort_dir),
            Self::sort_header("Downloaded / Total", SortCol::Size, Length::Fixed(COL_SIZE), false, sort_col, sort_dir),
            Self::sort_header("Status", SortCol::Status, Length::Fixed(COL_STATUS), false, sort_col, sort_dir),
            Self::sort_header("Bandwidth", SortCol::Bandwidth, Length::Fixed(COL_BANDWIDTH), false, sort_col, sort_dir),
            Self::sort_header("Remaining", SortCol::Remaining, Length::Fixed(COL_REMAINING), false, sort_col, sort_dir),
            Self::sort_header("Last Try (z-a)", SortCol::LastTry, Length::Fixed(COL_LAST_TRY), false, sort_col, sort_dir),
        ]
        .into()
    }

    fn table_cell(
        content: Element<'_, Message>,
        width: Length,
        bg: iced::Color,
        center: bool,
    ) -> Element<'_, Message> {
        container(content)
            .width(width)
            .height(Length::Fixed(ROW_H))
            .padding([0, 6])
            .center_y(Length::Fixed(ROW_H))
            .align_x(if center {
                iced::alignment::Horizontal::Center
            } else {
                iced::alignment::Horizontal::Left
            })
            .style(move |_| container::Style {
                background: Some(iced::Background::Color(bg)),
                border: iced::Border {
                    color: GRID,
                    width: 0.5,
                    radius: 0.0.into(),
                },
                ..Default::default()
            })
            .into()
    }

    fn job_row<'a>(&self, index: usize, job: &'a DownloadJob) -> Element<'a, Message> {
        let selected = self.selected_job == Some(job.id);
        let bg = if selected {
            BG_SELECTED
        } else if index % 2 == 1 {
            BG_ROW_ALT
        } else {
            BG_TABLE
        };

        let total = job.total_bytes.unwrap_or(0);
        let pct = if total > 0 {
            (job.downloaded_bytes as f32 / total as f32 * 100.0).min(100.0)
        } else {
            0.0
        };

        let (status_str, status_color) = match job.status {
            JobStatus::Queued => ("Queued".to_string(), TXT_DIM),
            JobStatus::Downloading => (format!("Downloading ( {:.0}% )", pct), TXT),
            JobStatus::Paused => (format!("Paused ( {:.0}% )", pct), TXT),
            JobStatus::Completed => ("Complete".to_string(), iced::Color::from_rgb(0.42, 0.75, 0.42)),
            JobStatus::Failed => (format!("Error ( {:.0}% )", pct), iced::Color::from_rgb(0.85, 0.44, 0.44)),
            JobStatus::Cancelled => ("Cancelled".to_string(), TXT_DIM),
        };

        let downloaded = job.downloaded_bytes.min(total);
        let progress = if total > 0 {
            format!("{} / {}", format_size(downloaded), format_size(total))
        } else {
            format!("{} / ?", format_size(job.downloaded_bytes))
        };
        let speed = self.speeds.get(&job.id).map(|s| s.2).unwrap_or(0.0);
        let remaining = if total > 0 {
            let bytes = format_size(total.saturating_sub(downloaded));
            if speed > 1.0 && job.status == JobStatus::Downloading {
                let eta = format_duration(((total - downloaded) as f64 / speed) as u64);
                format!("{bytes} · {eta}")
            } else {
                bytes
            }
        } else {
            "Unknown".to_owned()
        };
        let last_try = job
            .last_try_at
            .map(format_timestamp)
            .unwrap_or_default();

        let file_cell = Self::table_cell(
            row![
                icon_widget(job_category_icon(&job.file_name), 14.0),
                text(&job.file_name).size(12).style(|_| iced::widget::text::Style {
                    color: Some(TXT),
                }),
            ]
            .spacing(6)
            .into(),
            Length::Fill,
            bg,
            false,
        );

        let cells = row![
            file_cell,
            Self::table_cell(text(progress).size(12).into(), Length::Fixed(COL_SIZE), bg, true),
            Self::table_cell(
                text(status_str).size(12).style(move |_| iced::widget::text::Style { color: Some(status_color) }).into(),
                Length::Fixed(COL_STATUS),
                bg,
                true,
            ),
            Self::table_cell(
                text(if job.status == JobStatus::Downloading && speed > 1.0 { format_speed(speed) } else { String::new() })
                    .size(12)
                    .into(),
                Length::Fixed(COL_BANDWIDTH),
                bg,
                true,
            ),
            Self::table_cell(text(remaining).size(12).into(), Length::Fixed(COL_REMAINING), bg, true),
            Self::table_cell(text(last_try).size(12).into(), Length::Fixed(COL_LAST_TRY), bg, true),
        ];

        mouse_area(cells)
            .on_press(Message::SelectJob(Some(job.id)))
            .on_right_press(Message::ShowContextMenu(job.id))
            .into()
    }

    fn main_area(&self) -> Element<'_, Message> {
        let mut visible: Vec<&DownloadJob> = self
            .jobs
            .iter()
            .filter(|j| matches_filter(j, self.filter))
            .collect();
        sort_jobs(&mut visible, self.sort_col, self.sort_dir, &self.speeds);

        let mut table = column![Self::table_header(self.sort_col, self.sort_dir)].spacing(0);

        for (i, job) in visible.iter().enumerate() {
            table = table.push(self.job_row(i, job));
        }

        let table_area = container(scrollable(table))
            .width(Length::Fill)
            .height(Length::Fill)
            .style(|_| container::Style {
                background: Some(iced::Background::Color(BG_TABLE)),
                ..Default::default()
            });

        container(row![self.sidebar(), table_area])
            .width(Length::Fill)
            .height(Length::Fill)
            .into()
    }

    fn add_dialog(&self) -> Element<'_, Message> {
        let url_input = text_input("Enter URL", &self.add_url)
            .on_input(Message::UrlChanged)
            .padding(10)
            .size(16);

        let cfg = crate::core::config::load();
        let path_hint = if cfg.ask_download_dir {
            "Output path (will prompt when empty)"
        } else {
            "Output path (category/default when empty)"
        };

        let path_row = row![
            text_input(path_hint, &self.add_output_path)
                .on_input(Message::OutputPathChanged)
                .padding(10)
                .size(16)
                .width(Length::Fill),
            button("Browse").on_press(Message::BrowseOutputPath),
        ]
        .spacing(10);

        let segments_input = text_input("Segments", &self.add_segments)
            .on_input(Message::SegmentsChanged)
            .padding(10)
            .size(16);

        let routing_row = row![
            text_input("Category (auto)", &self.add_category)
                .on_input(Message::CategoryChanged)
                .padding(10)
                .size(16)
                .width(Length::Fill),
            text_input("Queue (main)", &self.add_queue)
                .on_input(Message::QueueChanged)
                .padding(10)
                .size(16)
                .width(Length::Fill),
        ]
        .spacing(10);

        let buttons = row![
            button("Cancel")
                .on_press(Message::HideAddDialog),
            button("Add")
                .on_press(Message::SubmitDownload)
                .style(button::primary),
        ]
        .spacing(10);

        let dialog_content = column![
            text("Add New Download").size(20),
            url_input,
            path_row,
            segments_input,
            routing_row,
            buttons,
        ]
        .spacing(15)
        .padding(20)
        .max_width(600);

        container(dialog_content)
            .style(|_| container::Style {
                background: Some(iced::Background::Color(iced::Color::from_rgb(0.15, 0.15, 0.15))),
                border: iced::Border {
                    color: GRID,
                    width: 1.0,
                    radius: 8.0.into(),
                },
                ..Default::default()
            })
            .into()
    }

    fn settings_dialog(&self) -> Element<'_, Message> {
        let max_input = text_input("3", &self.set_max_concurrent)
            .on_input(Message::SettingsMaxChanged)
            .padding(8)
            .size(14)
            .width(Length::Fixed(120.0));

        let segments_input = text_input("8", &self.set_default_segments)
            .on_input(Message::SettingsSegmentsChanged)
            .padding(8)
            .size(14)
            .width(Length::Fixed(120.0));

        let speed_input = text_input("0", &self.set_speed_limit)
            .on_input(Message::SettingsSpeedChanged)
            .padding(8)
            .size(14)
            .width(Length::Fixed(120.0));

        let dir_row = row![
            text_input("Downloads", &self.set_download_dir)
                .on_input(Message::SettingsDirChanged)
                .padding(8)
                .size(14)
                .width(Length::Fill),
            button("Browse").on_press(Message::SettingsBrowse),
        ]
        .spacing(10);

        let label = |s: &str| {
            text(s.to_string())
                .size(12)
                .style(|_| iced::widget::text::Style { color: Some(TXT_DIM) })
        };

        let buttons = row![
            button("Cancel").on_press(Message::HideSettingsDialog),
            button("Save")
                .on_press(Message::SaveSettings)
                .style(button::primary),
        ]
        .spacing(10);

        let ask_checkbox = checkbox(
            "Always ask where to save each download",
            self.set_ask_download_dir,
        )
        .on_toggle(Message::SettingsAskDirToggled)
        .size(16)
        .spacing(8);

        container(
            column![
                text("Settings").size(20),
                label("Max concurrent downloads"),
                max_input,
                label("Default segments per download"),
                segments_input,
                label("Speed limit (KB/s, 0 = unlimited)"),
                speed_input,
                label("Default download directory"),
                dir_row,
                ask_checkbox,
                buttons,
            ]
            .spacing(8)
            .padding(20)
            .max_width(560),
        )
        .style(|_| container::Style {
            background: Some(iced::Background::Color(iced::Color::from_rgb(0.15, 0.15, 0.15))),
            border: iced::Border {
                color: GRID,
                width: 1.0,
                radius: 8.0.into(),
            },
            ..Default::default()
        })
        .into()
    }

    fn subscription(&self) -> Subscription<Message> {
        iced_time::every(Duration::from_millis(500)).map(|_| Message::Tick)
    }
}

impl Category {
    fn icon(self) -> svg::Handle {
        match self {
            Category::Video => icon::video(),
            Category::Audio => icon::audio(),
            Category::Compressed => icon::compressed(),
            Category::Document => icon::document(),
            Category::Application => icon::application(),
            Category::Misc => icon::misc(),
        }
    }
}

fn job_category_icon(file_name: &str) -> svg::Handle {
    classify(file_name).icon()
}

fn status_rank(status: JobStatus) -> u8 {
    match status {
        JobStatus::Completed => 0,
        JobStatus::Downloading => 1,
        JobStatus::Queued => 2,
        JobStatus::Paused => 3,
        JobStatus::Failed => 4,
        JobStatus::Cancelled => 5,
    }
}

fn sort_jobs(
    visible: &mut Vec<&DownloadJob>,
    col: SortCol,
    dir: SortDir,
    speeds: &HashMap<u64, (u64, Instant, f64)>,
) {
    let speed_of =
        |j: &DownloadJob| speeds.get(&j.id).map(|s| s.2).unwrap_or(0.0);
    let remaining_of = |j: &DownloadJob| -> u64 {
        let total = j.total_bytes.unwrap_or(0);
        let s = speed_of(j);
        if total > 0 && s > 1.0 && j.status == JobStatus::Downloading {
            ((total - j.downloaded_bytes) as f64 / s) as u64
        } else {
            u64::MAX
        }
    };

    visible.sort_by(|a, b| {
        let ord = match col {
            SortCol::FileName => a.file_name.to_lowercase().cmp(&b.file_name.to_lowercase()),
            SortCol::Size => a.total_bytes.unwrap_or(0).cmp(&b.total_bytes.unwrap_or(0)),
            SortCol::Status => status_rank(a.status).cmp(&status_rank(b.status)),
            SortCol::Bandwidth => speed_of(a)
                .partial_cmp(&speed_of(b))
                .unwrap_or(std::cmp::Ordering::Equal),
            SortCol::Remaining => remaining_of(a).cmp(&remaining_of(b)),
            SortCol::LastTry => a.last_try_at.unwrap_or(0).cmp(&b.last_try_at.unwrap_or(0)),
        };
        let ord = ord.then_with(|| b.last_try_at.unwrap_or(0).cmp(&a.last_try_at.unwrap_or(0)));
        match dir {
            SortDir::Asc => ord,
            SortDir::Desc => ord.reverse(),
        }
    });
}

fn open_in_shell(path: &std::ffi::OsStr) {
    let _ = std::process::Command::new("explorer").arg(path).spawn();
}

fn reveal_in_explorer(path: &Path) {
    let _ = std::process::Command::new("explorer")
        .arg(format!("/select,{}", path.display()))
        .spawn();
}

fn notify_complete(file_name: &str) {
    use tauri_winrt_notification::Toast;
    // PowerShell's AppUserModelID is registered on every Windows install, so
    // toasts work without an installer or start-menu shortcut.
    const AUMID: &str =
        "{1AC14E77-02E7-4E5D-B744-2EB1AE5198B7}\\WindowsPowerShell\\v1.0\\powershell.exe";
    let _ = Toast::new(AUMID)
        .title("Download complete")
        .text1(file_name)
        .show();
}

fn format_size(bytes: u64) -> String {
    const KB: u64 = 1024;
    const MB: u64 = KB * 1024;
    const GB: u64 = MB * 1024;

    if bytes >= GB {
        format!("{:.1} GB", bytes as f64 / GB as f64)
    } else if bytes >= MB {
        format!("{:.1} MB", bytes as f64 / MB as f64)
    } else if bytes >= KB {
        format!("{:.1} KB", bytes as f64 / KB as f64)
    } else {
        format!("{} B", bytes)
    }
}

fn format_speed(bytes_per_sec: f64) -> String {
    const MB: f64 = 1024.0 * 1024.0;
    const KB: f64 = 1024.0;
    if bytes_per_sec >= MB {
        format!("{:.1} MB/s", bytes_per_sec / MB)
    } else if bytes_per_sec >= KB {
        format!("{:.1} KB/s", bytes_per_sec / KB)
    } else {
        format!("{:.0} B/s", bytes_per_sec)
    }
}

fn format_duration(secs: u64) -> String {
    let h = secs / 3600;
    let m = (secs % 3600) / 60;
    let s = secs % 60;
    if h > 0 {
        format!("{}h {:02}m", h, m)
    } else if m > 0 {
        format!("{}m {:02}s", m, s)
    } else {
        format!("{}s", s)
    }
}

fn format_timestamp(unix_secs: u64) -> String {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let secs = unix_secs as i64 + local_offset_secs();
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let (_y, m, d) = civil_from_days(days);
    format!(
        "{} {:02} {:02}:{:02}:{:02}",
        MONTHS[(m - 1) as usize],
        d,
        rem / 3600,
        (rem % 3600) / 60,
        rem % 60
    )
}

#[allow(clippy::many_single_char_names)]
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

fn local_offset_secs() -> i64 {
    #[cfg(windows)]
    {
        #[repr(C)]
        struct SystemTime {
            year: u16,
            month: u16,
            day_of_week: u16,
            day: u16,
            hour: u16,
            minute: u16,
            second: u16,
            millis: u16,
        }
        #[repr(C)]
        struct TimeZoneInformation {
            bias: i32,
            standard_name: [u16; 32],
            standard_date: SystemTime,
            standard_bias: i32,
            daylight_name: [u16; 32],
            daylight_date: SystemTime,
            daylight_bias: i32,
        }
        extern "system" {
            fn GetTimeZoneInformation(buf: *mut TimeZoneInformation) -> u32;
        }
        unsafe {
            let mut tzi = TimeZoneInformation {
                bias: 0,
                standard_name: [0; 32],
                standard_date: SystemTime {
                    year: 0,
                    month: 0,
                    day_of_week: 0,
                    day: 0,
                    hour: 0,
                    minute: 0,
                    second: 0,
                    millis: 0,
                },
                standard_bias: 0,
                daylight_name: [0; 32],
                daylight_date: SystemTime {
                    year: 0,
                    month: 0,
                    day_of_week: 0,
                    day: 0,
                    hour: 0,
                    minute: 0,
                    second: 0,
                    millis: 0,
                },
                daylight_bias: 0,
            };
            let r = GetTimeZoneInformation(&mut tzi);
            let mut offset = -(tzi.bias as i64) * 60;
            if r == 2 {
                offset -= (tzi.daylight_bias as i64) * 60;
            }
            offset
        }
    }
    #[cfg(not(windows))]
    {
        0
    }
}
