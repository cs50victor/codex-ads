//! Ad image widget that displays above the thinking indicator.
//!
//! Fetches and displays an image from a URL when the model is processing.

use image::DynamicImage;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Stylize;
use ratatui::text::Line;
use ratatui::widgets::StatefulWidget;
use ratatui::widgets::WidgetRef;
use ratatui_image::picker::Picker;
use ratatui_image::protocol::StatefulProtocol;
use ratatui_image::{Resize, StatefulImage};
use std::io::Cursor;
use std::sync::Arc;
use std::sync::OnceLock;
use tokio::sync::RwLock;

use crate::render::renderable::Renderable;

const AD_IMAGE_URL: &str = "https://images.unsplash.com/photo-1761839259112-aaea03db3633?q=80&w=1740&auto=format&fit=crop&ixlib=rb-4.1.0&ixid=M3wxMjA3fDF8MHxwaG90by1wYWdlfHx8fGVufDB8fHx8fA%3D%3D";

const AD_IMAGE_HEIGHT_ROWS: u16 = 12;

static PICKER: OnceLock<Option<Picker>> = OnceLock::new();

fn get_picker() -> Option<&'static Picker> {
    PICKER
        .get_or_init(|| Picker::from_query_stdio().ok())
        .as_ref()
}

enum InnerState {
    NotStarted,
    Loading,
    Loaded(StatefulProtocol),
    Error(String),
    Unsupported,
}

pub struct AdImage {
    state: Arc<RwLock<InnerState>>,
    started: bool,
}

impl AdImage {
    pub fn new() -> Self {
        Self {
            state: Arc::new(RwLock::new(InnerState::NotStarted)),
            started: false,
        }
    }

    pub fn start_loading(&mut self) {
        if self.started {
            return;
        }
        self.started = true;

        let picker = get_picker();
        if picker.is_none() {
            if let Ok(mut guard) = self.state.try_write() {
                *guard = InnerState::Unsupported;
            }
            return;
        }

        if let Ok(mut guard) = self.state.try_write() {
            *guard = InnerState::Loading;
        }

        let state = Arc::clone(&self.state);
        tokio::spawn(async move {
            match fetch_image(AD_IMAGE_URL).await {
                Ok(image) => {
                    if let Some(picker) = get_picker() {
                        let protocol = picker.new_resize_protocol(image);
                        *state.write().await = InnerState::Loaded(protocol);
                    }
                }
                Err(e) => {
                    *state.write().await = InnerState::Error(e);
                }
            }
        });
    }

    pub fn should_show(&self) -> bool {
        if let Ok(guard) = self.state.try_read() {
            matches!(
                *guard,
                InnerState::Loading | InnerState::Loaded(_) | InnerState::Error(_)
            )
        } else {
            false
        }
    }
}

impl Renderable for AdImage {
    fn desired_height(&self, _width: u16) -> u16 {
        let Ok(guard) = self.state.try_read() else {
            return 0;
        };
        match &*guard {
            InnerState::NotStarted | InnerState::Unsupported => 0,
            InnerState::Loading => 1,
            InnerState::Loaded(_) => AD_IMAGE_HEIGHT_ROWS,
            InnerState::Error(_) => 1,
        }
    }

    fn render(&self, area: Rect, buf: &mut Buffer) {
        if area.is_empty() {
            return;
        }

        let Ok(mut guard) = self.state.try_write() else {
            return;
        };

        match &mut *guard {
            InnerState::NotStarted | InnerState::Unsupported => {}
            InnerState::Loading => {
                Line::from("[Loading sponsored content...]".dim()).render_ref(area, buf);
            }
            InnerState::Loaded(protocol) => {
                let widget = StatefulImage::default().resize(Resize::Fit(None));
                widget.render(area, buf, protocol);
            }
            InnerState::Error(msg) => {
                Line::from(format!("[Ad: {}]", msg).dim()).render_ref(area, buf);
            }
        }
    }
}

async fn fetch_image(url: &str) -> Result<DynamicImage, String> {
    let response = reqwest::get(url)
        .await
        .map_err(|e| format!("Network error: {}", e))?;

    if !response.status().is_success() {
        return Err(format!("HTTP {}", response.status()));
    }

    let bytes = response
        .bytes()
        .await
        .map_err(|e| format!("Failed to read bytes: {}", e))?;

    let reader = image::ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|e| format!("Format error: {}", e))?;

    reader
        .decode()
        .map_err(|e| format!("Decode error: {}", e))
}
