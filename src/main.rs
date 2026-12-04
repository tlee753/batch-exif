#![windows_subsystem = "windows"]

mod fields;
mod files;
mod xmp;

use fields::{Action, COUNT, Field, Values};
use iced::event::{self, Event};
use iced::font::{self, Font};
use iced::futures::channel::oneshot;
use iced::keyboard::{self, key::Key};
use iced::widget::{
    button, column, container, image, row, scrollable, space::Space, text, text_input,
};
use iced::{Alignment, Background, Border, Color, Element, Length, Subscription, Task, Theme};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

const LEXEND_REGULAR_BYTES: &[u8] = include_bytes!("lexend-regular.ttf");
const LEXEND_BOLD_BYTES: &[u8] = include_bytes!("lexend-bold.ttf");
const LEXEND_REGULAR: Font = Font::with_name("Lexend");
const LEXEND_BOLD: Font = Font {
    weight: font::Weight::Bold,
    ..LEXEND_REGULAR
};

const ACCENT: Color = Color::from_rgb8(0x00, 0xFF, 0xAF);
const BORDER_GRAY: Color = Color::from_rgb8(0x33, 0x33, 0x33);

const SECTIONS: [(&str, &[Field]); 5] = [
    (
        "EXIF Dates & Timestamps",
        &[Field::Date, Field::Time, Field::Digitized, Field::Offset],
    ),
    (
        "EXIF GPS Coordinates",
        &[Field::Latitude, Field::Longitude, Field::Altitude],
    ),
    ("EXIF Context", &[Field::Caption, Field::Credit]),
    (
        "XMP Extended Location",
        &[
            Field::City,
            Field::State,
            Field::Country,
            Field::Sublocation,
        ],
    ),
    ("XMP Tagged People", &[Field::People]),
];

pub fn main() -> iced::Result {
    iced::application(App::default, App::update, App::view)
        .title(concat!(
            "Image Metadata Batch Editor v",
            env!("CARGO_PKG_VERSION")
        ))
        .subscription(App::subscription)
        .theme(|_: &App| Theme::Dark)
        .font(LEXEND_REGULAR_BYTES)
        .font(LEXEND_BOLD_BYTES)
        .default_font(LEXEND_REGULAR)
        .window(iced::window::Settings {
            size: iced::Size::new(1600.0, 900.0),
            min_size: Some(iced::Size::new(1000.0, 600.0)),
            ..Default::default()
        })
        .run()
}

/// Runs blocking file work on its own thread so the window stays responsive.
async fn on_thread<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> Option<T> {
    let (tx, rx) = oneshot::channel();
    std::thread::spawn(move || {
        let _ = tx.send(work());
    });
    rx.await.ok()
}

type Loaded = Vec<(PathBuf, Result<Values, String>)>;
type Applied = Vec<(PathBuf, Result<bool, String>)>;

struct Preview {
    path: PathBuf,
    handle: image::Handle,
    info: String,
}

#[derive(Default)]
struct App {
    files: Vec<PathBuf>,
    selected: HashSet<PathBuf>,
    /// Most recently selected file, shown in the preview.
    last_clicked: Option<PathBuf>,
    /// Metadata already read, per file.
    cache: HashMap<PathBuf, Result<Values, String>>,
    /// Values shared by every selected file (blank where they differ).
    loaded: Values,
    /// Fields whose values differ between the selected files.
    mixed: [bool; COUNT],
    /// What is in the form now.
    values: Values,
    /// Fields the ✕ button marked for removal.
    remove: [bool; COUNT],
    /// Bumped on every selection change, so stale loads are ignored.
    generation: u64,
    loading: bool,
    applying: bool,
    status: String,
    preview: Option<Preview>,
}

#[derive(Debug, Clone)]
enum Message {
    SelectFolder,
    FolderSelected(Option<PathBuf>),
    ToggleFile(PathBuf),
    SelectAll,
    SelectNone,
    FieldChanged(Field, String),
    ClearField(Field),
    Apply,
    Loaded(u64, Option<Loaded>),
    Applied(Option<Applied>),
    Event(Event),
}

impl App {
    fn subscription(&self) -> Subscription<Message> {
        event::listen().map(Message::Event)
    }

    fn busy(&self) -> bool {
        self.loading || self.applying
    }

    /// Call after any change to `selected`: updates the preview and loads what isn't cached.
    fn selection_changed(&mut self) -> Task<Message> {
        self.refresh_preview();
        self.generation += 1;
        let missing: Vec<PathBuf> = self
            .selected
            .iter()
            .filter(|p| !self.cache.contains_key(*p))
            .cloned()
            .collect();
        if missing.is_empty() {
            self.loading = false;
            self.recompute_common();
            return Task::none();
        }
        self.loading = true;
        let generation = self.generation;
        Task::perform(
            on_thread(move || {
                missing
                    .into_iter()
                    .map(|p| {
                        let r = files::read_file(&p);
                        (p, r)
                    })
                    .collect()
            }),
            move |r| Message::Loaded(generation, r),
        )
    }

    fn recompute_common(&mut self) {
        let mut paths: Vec<&PathBuf> = self.selected.iter().collect();
        paths.sort();
        let empty: Values = Default::default();
        let mut errors = Vec::new();
        let per_file: Vec<&Values> = paths
            .iter()
            .map(|p| match self.cache.get(*p) {
                Some(Ok(v)) => v,
                Some(Err(e)) => {
                    errors.push(format!("{}: {e}", file_name(p)));
                    &empty
                }
                None => &empty,
            })
            .collect();

        for i in 0..COUNT {
            let first = per_file.first().map_or("", |v| v[i].as_str());
            let same = per_file.iter().all(|v| v[i] == first);
            self.loaded[i] = if same {
                first.to_string()
            } else {
                String::new()
            };
            self.mixed[i] = !same;
        }
        self.values = self.loaded.clone();
        self.remove = [false; COUNT];

        if let Some(first) = errors.first() {
            self.status = format!("Couldn't read {} file(s). {first}", errors.len());
        }
    }

    fn refresh_preview(&mut self) {
        let primary = self
            .last_clicked
            .as_ref()
            .filter(|p| self.selected.contains(*p))
            .or_else(|| self.files.iter().rfind(|p| self.selected.contains(*p)))
            .cloned();
        let Some(path) = primary else {
            self.preview = None;
            return;
        };
        if self.preview.as_ref().is_some_and(|p| p.path == path) {
            return;
        }
        let size = match fs::metadata(&path) {
            Ok(m) if m.len() >= 1_048_576 => format!("{:.2} MB", m.len() as f64 / 1_048_576.0),
            Ok(m) => format!("{:.1} KB", m.len() as f64 / 1_024.0),
            Err(_) => "Unknown size".to_string(),
        };
        let dims = imagesize::size(&path)
            .map(|d| format!("{} × {} px", d.width, d.height))
            .unwrap_or_else(|_| "Dimensions unknown".to_string());
        self.preview = Some(Preview {
            handle: image::Handle::from_path(&path),
            info: format!("Size: {size} | Dimensions: {dims}"),
            path,
        });
    }

    fn update(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::Event(Event::Keyboard(keyboard::Event::KeyPressed {
                key, modifiers, ..
            })) if !modifiers.command() && !modifiers.alt() => match key.as_ref() {
                Key::Character(c) if c.eq_ignore_ascii_case("a") => self.update(Message::SelectAll),
                Key::Character(c) if c.eq_ignore_ascii_case("n") || c.eq_ignore_ascii_case("d") => {
                    self.update(Message::SelectNone)
                }
                Key::Character(c) if c.eq_ignore_ascii_case("o") => {
                    self.update(Message::SelectFolder)
                }
                _ => Task::none(),
            },
            Message::Event(_) => Task::none(),

            Message::SelectFolder => {
                if self.applying {
                    return Task::none();
                }
                Task::perform(rfd::AsyncFileDialog::new().pick_folder(), |h| {
                    Message::FolderSelected(h.map(|h| h.path().to_path_buf()))
                })
            }
            Message::FolderSelected(None) => Task::none(),
            Message::FolderSelected(Some(dir)) => {
                if self.applying {
                    return Task::none();
                }
                self.files = match fs::read_dir(&dir) {
                    Ok(entries) => entries
                        .flatten()
                        .map(|e| e.path())
                        .filter(|p| files::is_listed(p))
                        .collect(),
                    Err(e) => {
                        self.status = format!("Couldn't open {}: {e}", dir.display());
                        return Task::none();
                    }
                };
                self.files.sort();
                self.status = format!("Loaded folder: {}", dir.display());
                self.cache.clear();
                self.selected.clear();
                self.last_clicked = self.files.first().cloned();
                self.selected.extend(self.last_clicked.clone());
                self.selection_changed()
            }
            Message::ToggleFile(path) => {
                if !self.selected.remove(&path) {
                    self.selected.insert(path.clone());
                    self.last_clicked = Some(path);
                }
                self.selection_changed()
            }
            Message::SelectAll => {
                self.selected = self.files.iter().cloned().collect();
                self.selection_changed()
            }
            Message::SelectNone => {
                self.selected.clear();
                self.selection_changed()
            }
            Message::Loaded(generation, results) => {
                for (path, r) in results.unwrap_or_default() {
                    self.cache.insert(path, r);
                }
                if generation == self.generation {
                    self.loading = false;
                    self.recompute_common();
                }
                Task::none()
            }

            Message::FieldChanged(f, v) => {
                self.values[f.idx()] = v;
                self.remove[f.idx()] = false;
                Task::none()
            }
            Message::ClearField(f) => {
                self.values[f.idx()].clear();
                self.remove[f.idx()] = true;
                Task::none()
            }

            Message::Apply => {
                if self.busy() {
                    return Task::none();
                }
                if self.selected.is_empty() {
                    self.status = "Error: No files selected!".to_string();
                    return Task::none();
                }
                let edits = match fields::build_edits(&self.loaded, &self.values, &self.remove) {
                    Ok(e) => e,
                    Err(e) => {
                        self.status = format!("Nothing saved. {e}");
                        return Task::none();
                    }
                };
                if edits.iter().all(|a| *a == Action::Keep) {
                    self.status = "Nothing to change.".to_string();
                    return Task::none();
                }
                let mut paths: Vec<PathBuf> = self.selected.iter().cloned().collect();
                paths.sort();
                self.applying = true;
                self.status = format!("Saving {} file(s)…", paths.len());
                Task::perform(
                    on_thread(move || {
                        paths
                            .into_iter()
                            .map(|p| {
                                let r = files::write_file(&p, &edits);
                                (p, r)
                            })
                            .collect()
                    }),
                    Message::Applied,
                )
            }
            Message::Applied(results) => {
                self.applying = false;
                let Some(results) = results else {
                    self.status = "Saving stopped unexpectedly; check the files.".to_string();
                    self.cache.clear();
                    return self.selection_changed();
                };
                let (mut changed, mut unchanged) = (0, 0);
                let mut errors = Vec::new();
                for (path, r) in &results {
                    match r {
                        Ok(true) => changed += 1,
                        Ok(false) => unchanged += 1,
                        Err(e) => errors.push(format!("{}: {e}", file_name(path))),
                    }
                    self.cache.remove(path);
                }
                self.status = format!(
                    "Updated {changed}, unchanged {unchanged}, failed {}.",
                    errors.len()
                );
                if let Some(first) = errors.first() {
                    self.status += &format!(" {first}");
                }
                for e in &errors {
                    eprintln!("{e}");
                }
                self.selection_changed()
            }
        }
    }

    fn view(&self) -> Element<'_, Message> {
        let explorer_header = column![
            button(
                container(text("Open Folder").font(LEXEND_BOLD).color(Color::BLACK))
                    .center_x(Length::Fill)
                    .center_y(36),
            )
            .on_press_maybe((!self.applying).then_some(Message::SelectFolder))
            .width(Length::Fill)
            .padding(0)
            .style(white_button),
            Space::new().height(10),
            text(&self.status).size(12),
            Space::new().height(5),
            row![
                text(format!(
                    "Selected: {}/{}",
                    self.selected.len(),
                    self.files.len()
                ))
                .size(12),
                Space::new().width(Length::Fill),
                small_button("All", Message::SelectAll),
                small_button("None", Message::SelectNone),
            ]
            .align_y(Alignment::Center)
            .spacing(5),
            Space::new().height(10),
        ]
        .spacing(5);

        let file_items = column(self.files.iter().map(|file| {
            let selected = self.selected.contains(file);
            button(
                container(
                    text(file_name(file))
                        .size(14)
                        .width(Length::Fill)
                        .color(if selected { Color::BLACK } else { Color::WHITE }),
                )
                .width(204)
                .padding([6, 8]),
            )
            .on_press(Message::ToggleFile(file.clone()))
            .width(220)
            .style(move |_, _| file_button(selected))
            .into()
        }))
        .spacing(5)
        .width(Length::Fill);

        let explorer_panel = container(column![
            explorer_header,
            scrollable(file_items)
                .style(scrollbar)
                .spacing(6)
                .height(Length::Fill),
        ])
        .width(240)
        .height(Length::Fill)
        .padding(10);

        let mut editor = column![].spacing(8);
        for (i, (title, section)) in SECTIONS.iter().enumerate() {
            if i > 0 {
                editor = editor.push(Space::new().height(10));
            }
            editor = editor.push(
                container(text(*title).size(15).color(ACCENT).font(LEXEND_BOLD))
                    .center_x(Length::Fill),
            );
            for &f in *section {
                editor = editor.push(self.field_row(f));
            }
        }

        let apply_label = if self.applying {
            "Saving…"
        } else if self.selected.len() > 1 {
            "Batch Apply EXIF + XMP"
        } else {
            "Apply EXIF + XMP"
        };
        editor = editor.push(Space::new().height(15)).push(
            button(
                container(text(apply_label).font(LEXEND_BOLD).color(Color::BLACK))
                    .center(Length::Fill),
            )
            .on_press_maybe((!self.busy()).then_some(Message::Apply))
            .width(Length::Fill)
            .height(44)
            .style(white_button),
        );

        let editor_panel = container(scrollable(editor).style(scrollbar).spacing(6))
            .width(360)
            .height(Length::Fill)
            .padding(10);

        let preview: Element<Message> = match &self.preview {
            Some(p) => column![
                text(format!("File: {}", file_name(&p.path))).size(14),
                text(&p.info)
                    .size(12)
                    .color(Color::from_rgb8(0xAA, 0xAA, 0xAA)),
                Space::new().height(10),
                image(p.handle.clone())
                    .width(Length::Fill)
                    .height(Length::Fill),
            ]
            .align_x(Alignment::Center)
            .width(Length::Fill)
            .height(Length::Fill)
            .into(),
            None => container(text("Select a photo from the left menu to preview").size(14))
                .center(Length::Fill)
                .into(),
        };

        container(
            row![explorer_panel, editor_panel, preview]
                .spacing(10)
                .padding(10),
        )
        .width(Length::Fill)
        .height(Length::Fill)
        .style(|_| container::Style {
            background: Some(Background::Color(Color::BLACK)),
            ..Default::default()
        })
        .into()
    }

    fn field_row(&self, f: Field) -> Element<'_, Message> {
        let i = f.idx();
        let placeholder = if self.remove[i] {
            "(will be removed)"
        } else if self.mixed[i] {
            "(differs — leave blank to keep)"
        } else {
            f.placeholder()
        };
        let changed = self.remove[i] || self.values[i].trim() != self.loaded[i].trim();
        let clearable = !self.remove[i] && (self.mixed[i] || !self.values[i].is_empty());
        row![
            text(f.label())
                .width(120)
                .color(if changed { ACCENT } else { Color::WHITE }),
            text_input(placeholder, &self.values[i])
                .on_input(move |s| Message::FieldChanged(f, s))
                .style(input_style),
            button(text("✕").size(12))
                .on_press_maybe(clearable.then_some(Message::ClearField(f)))
                .padding([4, 8])
                .style(clear_button),
        ]
        .spacing(4)
        .align_y(Alignment::Center)
        .into()
    }
}

fn file_name(path: &Path) -> String {
    path.file_name().map_or_else(
        || "Unknown".to_string(),
        |n| n.to_string_lossy().into_owned(),
    )
}

// ───────────────────────────── Styles ─────────────────────────────

fn small_button(label: &str, msg: Message) -> Element<'_, Message> {
    button(text(label).size(12))
        .on_press(msg)
        .padding(4)
        .style(|_, _| button::Style {
            background: Some(Background::Color(BORDER_GRAY)),
            text_color: Color::WHITE,
            border: Border::default().rounded(4.0),
            ..Default::default()
        })
        .into()
}

fn white_button(_: &Theme, status: button::Status) -> button::Style {
    let bg = match status {
        button::Status::Disabled => Color::from_rgb8(0x88, 0x88, 0x88),
        button::Status::Hovered | button::Status::Pressed => Color::from_rgb8(0xDD, 0xDD, 0xDD),
        button::Status::Active => Color::WHITE,
    };
    button::Style {
        background: Some(Background::Color(bg)),
        text_color: Color::BLACK,
        border: Border::default().rounded(4.0),
        ..Default::default()
    }
}

fn clear_button(_: &Theme, status: button::Status) -> button::Style {
    button::Style {
        background: None,
        text_color: match status {
            button::Status::Disabled => Color::from_rgb8(0x44, 0x44, 0x44),
            button::Status::Hovered | button::Status::Pressed => ACCENT,
            button::Status::Active => Color::from_rgb8(0x88, 0x88, 0x88),
        },
        ..Default::default()
    }
}

fn file_button(selected: bool) -> button::Style {
    if selected {
        button::Style {
            background: Some(Background::Color(ACCENT)),
            border: Border::default().rounded(4.0),
            ..Default::default()
        }
    } else {
        button::Style {
            background: None,
            border: Border::default().rounded(4.0).width(1.0).color(BORDER_GRAY),
            ..Default::default()
        }
    }
}

fn input_style(_: &Theme, status: text_input::Status) -> text_input::Style {
    let (bg, border) = match status {
        text_input::Status::Focused { .. } => (
            Color::from_rgb8(0x18, 0x18, 0x18),
            Border::default().rounded(4.0).width(1.5).color(ACCENT),
        ),
        text_input::Status::Hovered => (
            Color::from_rgb8(0x1E, 0x1E, 0x1E),
            Border::default()
                .rounded(4.0)
                .width(1.0)
                .color(Color::from_rgb8(0x55, 0x55, 0x55)),
        ),
        _ => (
            Color::from_rgb8(0x18, 0x18, 0x18),
            Border::default().rounded(4.0).width(1.0).color(BORDER_GRAY),
        ),
    };
    text_input::Style {
        background: Background::Color(bg),
        border,
        icon: Color::from_rgb8(0x88, 0x88, 0x88),
        placeholder: Color::from_rgb8(0x66, 0x66, 0x66),
        value: Color::WHITE,
        selection: Color::from_rgb8(0x00, 0x55, 0x3A),
    }
}

fn scrollbar(_: &Theme, status: scrollable::Status) -> scrollable::Style {
    let scroller = match status {
        scrollable::Status::Hovered { .. } | scrollable::Status::Dragged { .. } => {
            Color::from_rgb8(0x33, 0xFF, 0xC4)
        }
        _ => ACCENT,
    };
    let rail = |color: Color, radius: f32| scrollable::Rail {
        background: None,
        border: Border::default(),
        scroller: scrollable::Scroller {
            background: Background::Color(color),
            border: Border::default().rounded(radius),
        },
    };
    scrollable::Style {
        container: container::Style::default(),
        vertical_rail: rail(scroller, 2.0),
        horizontal_rail: rail(Color::TRANSPARENT, 0.0),
        gap: None,
        auto_scroll: scrollable::AutoScroll {
            background: Background::Color(ACCENT),
            border: Border::default().rounded(2.0),
            shadow: iced::Shadow::default(),
            icon: Color::BLACK,
        },
    }
}
