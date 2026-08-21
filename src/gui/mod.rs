use iced::widget::{button, column, container, progress_bar, row, scrollable, text, text_input};
use iced::{Element, Length, Subscription, Task, Theme};
use std::time::Duration;

use crate::core::job::{DownloadJob, JobStatus};
use crate::core::state;

pub fn launch() -> iced::Result {
    iced::application("sdm", SdmApp::update, SdmApp::view)
        .subscription(SdmApp::subscription)
        .theme(|_| Theme::TokyoNight)
        .run()
}

struct SdmApp {
    jobs: Vec<DownloadJob>,
    show_add_dialog: bool,
    add_url: String,
    add_output_path: String,
    add_segments: String,
}

impl Default for SdmApp {
    fn default() -> Self {
        let registry = state::load_registry();
        Self {
            jobs: registry.jobs,
            show_add_dialog: false,
            add_url: String::new(),
            add_output_path: String::new(),
            add_segments: "4".to_string(),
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
    SubmitDownload,
    BrowseOutputPath,
    PauseJob(u64),
    ResumeJob(u64),
    CancelJob(u64),
}

impl SdmApp {
    fn update(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::Tick => {
                let registry = state::load_registry();
                self.jobs = registry.jobs;
                Task::none()
            }
            Message::ShowAddDialog => {
                self.show_add_dialog = true;
                self.add_url = String::new();
                self.add_output_path = state::default_download_dir().to_string_lossy().into_owned();
                self.add_segments = "4".to_string();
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
            Message::BrowseOutputPath => {
                if let Some(path) = rfd::FileDialog::new()
                    .set_directory(&self.add_output_path)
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
                let output_path = if self.add_output_path.is_empty() {
                    state::default_download_dir().to_string_lossy().into_owned()
                } else {
                    self.add_output_path.clone()
                };
                let segments = self.add_segments.parse::<u64>().unwrap_or(4);

                // Use the existing add command logic
                let result = crate::cli::add_download(&url, Some(output_path), segments);
                
                if let Err(e) = result {
                    eprintln!("Failed to add download: {}", e);
                }

                self.show_add_dialog = false;
                Task::none()
            }
            Message::PauseJob(id) => {
                let url = self.jobs.iter().find(|j| j.id == id).map(|j| j.url.clone()).unwrap_or_default();
                std::thread::spawn(move || {
                    let cfg = crate::core::config::load();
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
                std::thread::spawn(move || {
                    if let Err(e) = crate::cli::cmd_cancel(id) {
                        eprintln!("Failed to cancel job {}: {}", id, e);
                    }
                });
                Task::none()
            }
        }
    }

    fn view(&self) -> Element<'_, Message> {
        let toolbar = row![
            button("Add Download")
                .on_press(Message::ShowAddDialog)
                .style(button::primary),
        ]
        .spacing(10);

        let header = row![
            text("ID").width(Length::Fixed(50.0)),
            text("Filename").width(Length::Fill),
            text("Progress").width(Length::Fixed(150.0)),
            text("Status").width(Length::Fixed(100.0)),
            text("Actions").width(Length::Fixed(200.0)),
        ]
        .spacing(10)
        .padding(10);

        let job_list = self.jobs.iter().fold(column![].spacing(5), |col, job| {
            let total = job.total_bytes.unwrap_or(0);
            let progress_value = if total > 0 {
                (job.downloaded_bytes as f32 / total as f32).min(1.0)
            } else {
                0.0
            };
            
            let progress_text = if total > 0 {
                format!(
                    "{:.1}% ({} / {})",
                    progress_value * 100.0,
                    format_size(job.downloaded_bytes),
                    format_size(total)
                )
            } else {
                format_size(job.downloaded_bytes)
            };

            let actions = row![
                if job.status == JobStatus::Downloading {
                    button("Pause")
                        .on_press(Message::PauseJob(job.id))
                        .style(button::secondary)
                } else if job.status == JobStatus::Paused {
                    button("Resume")
                        .on_press(Message::ResumeJob(job.id))
                        .style(button::primary)
                } else {
                    button("Resume")
                        .style(button::secondary)
                },
                button("Cancel")
                    .on_press(Message::CancelJob(job.id))
                    .style(button::danger),
            ]
            .spacing(5);

            col.push(
                row![
                    text(format!("{}", job.id)).width(Length::Fixed(50.0)),
                    text(&job.file_name).width(Length::Fill),
                    column![
                        progress_bar(0.0..=1.0, progress_value),
                        text(progress_text).size(12),
                    ]
                    .width(Length::Fixed(150.0))
                    .spacing(2),
                    text(format_status(&job.status)).width(Length::Fixed(100.0)),
                    actions.width(Length::Fixed(200.0)),
                ]
                .spacing(10)
                .padding(5),
            )
        });

        let content = column![
            text("sdm — download manager").size(24),
            toolbar,
            container(header).style(|_theme: &Theme| container::Style {
                background: Some(iced::Background::Color(iced::Color::from_rgb(0.2, 0.2, 0.2))),
                ..Default::default()
            }),
            scrollable(job_list).height(Length::Fill),
        ]
        .spacing(10)
        .padding(20);

        let base = container(content)
            .width(Length::Fill)
            .height(Length::Fill);

        if self.show_add_dialog {
            let dialog = self.add_dialog();
            column![base, dialog].into()
        } else {
            base.into()
        }
    }

    fn add_dialog(&self) -> Element<'_, Message> {
        let url_input = text_input("Enter URL", &self.add_url)
            .on_input(Message::UrlChanged)
            .padding(10)
            .size(16);

        let path_row = row![
            text_input("Output path", &self.add_output_path)
                .on_input(Message::OutputPathChanged)
                .padding(10)
                .size(16)
                .width(Length::Fill),
            button("Browse").on_press(Message::BrowseOutputPath),
        ]
        .spacing(10);

        let segments_input = text_input("Segments (default: 4)", &self.add_segments)
            .on_input(Message::SegmentsChanged)
            .padding(10)
            .size(16);

        let buttons = row![
            button("Cancel")
                .on_press(Message::HideAddDialog)
                .style(button::secondary),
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
            buttons,
        ]
        .spacing(15)
        .padding(20)
        .max_width(600);

        container(dialog_content)
            .width(Length::Fill)
            .height(Length::Shrink)
            .style(|_theme: &Theme| container::Style {
                background: Some(iced::Background::Color(iced::Color::from_rgb(0.15, 0.15, 0.15))),
                border: iced::Border {
                    color: iced::Color::from_rgb(0.3, 0.3, 0.3),
                    width: 1.0,
                    radius: 8.0.into(),
                },
                ..Default::default()
            })
            .into()
    }

    fn subscription(&self) -> Subscription<Message> {
        iced::time::every(Duration::from_millis(500)).map(|_| Message::Tick)
    }
}

fn format_size(bytes: u64) -> String {
    const KB: u64 = 1024;
    const MB: u64 = KB * 1024;
    const GB: u64 = MB * 1024;

    if bytes >= GB {
        format!("{:.2} GB", bytes as f64 / GB as f64)
    } else if bytes >= MB {
        format!("{:.2} MB", bytes as f64 / MB as f64)
    } else if bytes >= KB {
        format!("{:.2} KB", bytes as f64 / KB as f64)
    } else {
        format!("{} B", bytes)
    }
}

fn format_status(status: &JobStatus) -> String {
    match status {
        JobStatus::Queued => "Queued".to_string(),
        JobStatus::Downloading => "Downloading".to_string(),
        JobStatus::Paused => "Paused".to_string(),
        JobStatus::Completed => "Completed".to_string(),
        JobStatus::Failed => "Failed".to_string(),
        JobStatus::Cancelled => "Cancelled".to_string(),
    }
}
