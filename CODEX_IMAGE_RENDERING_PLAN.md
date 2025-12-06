# OpenAI Codex CLI - Terminal Image Rendering Implementation Plan

## 1. Executive Summary

This document outlines a comprehensive plan to add high-quality terminal image rendering to OpenAI Codex CLI. The implementation leverages `ratatui-image` as the primary rendering library, with optimizations learned from Yazi and viuer.

**Current State**: Images in markdown are explicitly ignored (`Tag::Image { .. } => {}`).

**Target State**: Full image rendering with automatic protocol detection (Kitty, Sixel, iTerm2) and universal halfblock fallback.

**Estimated Effort**: 3-5 days for core implementation, +2 days for polish/testing.

**Key Benefits**:
- Native image display in chat responses
- Automatic terminal capability detection
- Graceful degradation to text fallback
- Async image processing (no UI blocking)

---

## 2. Dependencies to Add

### Cargo.toml Changes (`codex-rs/tui/Cargo.toml`)

```toml
[dependencies]
# Primary image rendering - integrates with ratatui
ratatui-image = { version = "4.0", features = ["crossterm", "serde"] }

# Sixel encoding (used by ratatui-image internally, but explicit for feature flags)
icy_sixel = "0.1"

# Image processing (already present, ensure these features)
image = { version = "0.25", features = ["jpeg", "png", "gif", "webp", "bmp"] }

# Async image loading
tokio = { version = "1", features = ["sync", "fs"] }

# Optional: Better color quantization for sixel (from yazi research)
quantette = "0.2"
```

### Feature Flags

```toml
[features]
default = ["image-rendering"]
image-rendering = ["ratatui-image", "icy_sixel"]
sixel = ["ratatui-image/sixel"]  # Explicit sixel support
```

---

## 3. Architecture Overview

```
+-----------------------------------------------------------------------------------+
|                              CODEX TUI APPLICATION                                 |
+-----------------------------------------------------------------------------------+
|                                                                                    |
|  +------------------+     +---------------------+     +------------------------+   |
|  | markdown_render  |     |   ImageRenderer     |     |   TerminalCapabilities |   |
|  |------------------|     |---------------------|     |------------------------|   |
|  | - parse_markdown |---->| - render_image()    |<----| - detect_protocol()    |   |
|  | - Tag::Image     |     | - load_async()      |     | - get_cell_size()      |   |
|  | - extract_url()  |     | - resize_encode()   |     | - query_kitty/sixel    |   |
|  +------------------+     +---------------------+     +------------------------+   |
|           |                        |                            |                  |
|           v                        v                            v                  |
|  +------------------+     +---------------------+     +------------------------+   |
|  | ImageHistoryCell |     |   ratatui-image     |     |   Protocol Selection   |   |
|  |------------------|     |---------------------|     |------------------------|   |
|  | - image_data     |     | - Picker            |     | 1. Kitty (best)        |   |
|  | - protocol_state |     | - StatefulProtocol  |     | 2. iTerm2              |   |
|  | - display_lines()|     | - StatefulImage     |     | 3. Sixel               |   |
|  +------------------+     +---------------------+     | 4. Halfblocks (fallback)|  |
|           |                        |                  +------------------------+   |
|           v                        v                                               |
|  +------------------+     +---------------------+                                   |
|  |   ChatWidget     |     |   Frame Buffer      |                                   |
|  |------------------|     |---------------------|                                   |
|  | - render()       |---->| - render_widget()   |                                   |
|  | - history_cells  |     | - protocol output   |                                   |
|  +------------------+     +---------------------+                                   |
|                                                                                    |
+-----------------------------------------------------------------------------------+
                                      |
                                      v
+-----------------------------------------------------------------------------------+
|                              TERMINAL EMULATOR                                     |
|  +-------------+  +-------------+  +-------------+  +-------------+               |
|  |   Kitty     |  |   iTerm2    |  |   Sixel     |  |  Halfblocks |               |
|  | (graphics)  |  | (inline)    |  | (legacy)    |  | (universal) |               |
|  +-------------+  +-------------+  +-------------+  +-------------+               |
+-----------------------------------------------------------------------------------+
```

### Data Flow

```
1. Markdown Input
   |
   v
2. pulldown_cmark Parser --> Tag::Image event
   |
   v
3. ImageLoader (async)
   |- URL/Path extraction
   |- Fetch image bytes (http/file)
   |- Decode with `image` crate
   |
   v
4. ImageHistoryCell created
   |- Stores DynamicImage
   |- Stores render state
   |
   v
5. Rendering Pipeline
   |- Picker detects terminal protocol
   |- StatefulProtocol resize/encode
   |- Frame buffer output
   |
   v
6. Terminal Display
```

---

## 4. Step-by-Step Implementation

### Phase 1: Core Infrastructure (Day 1-2)

#### Step 1.1: Create Terminal Capabilities Module

**File**: `codex-rs/tui/src/terminal_capabilities.rs` (new)

```rust
use ratatui_image::picker::{Picker, ProtocolType};
use std::sync::OnceLock;

static PICKER: OnceLock<Picker> = OnceLock::new();

pub struct TerminalCapabilities {
    picker: &'static Picker,
}

impl TerminalCapabilities {
    pub fn get() -> Self {
        let picker = PICKER.get_or_init(|| {
            Picker::from_termios()
                .unwrap_or_else(|_| Picker::new((8, 16))) // fallback cell size
        });
        Self { picker }
    }

    pub fn picker(&self) -> &Picker {
        self.picker
    }

    pub fn protocol_type(&self) -> ProtocolType {
        self.picker.protocol_type()
    }

    pub fn supports_graphics(&self) -> bool {
        !matches!(self.protocol_type(), ProtocolType::Halfblocks)
    }

    pub fn font_size(&self) -> (u16, u16) {
        self.picker.font_size()
    }
}
```

#### Step 1.2: Create Image Renderer Module

**File**: `codex-rs/tui/src/image_renderer.rs` (new)

```rust
use image::DynamicImage;
use ratatui::layout::Rect;
use ratatui::Frame;
use ratatui_image::protocol::StatefulProtocol;
use ratatui_image::{Resize, StatefulImage};
use std::sync::Arc;
use tokio::sync::Mutex;

use crate::terminal_capabilities::TerminalCapabilities;

pub struct ImageRenderState {
    protocol: Arc<Mutex<Box<dyn StatefulProtocol>>>,
    source_dimensions: (u32, u32),
}

impl ImageRenderState {
    pub fn new(image: DynamicImage) -> Self {
        let caps = TerminalCapabilities::get();
        let protocol = caps.picker().new_resize_protocol(image.clone());

        Self {
            protocol: Arc::new(Mutex::new(protocol)),
            source_dimensions: (image.width(), image.height()),
        }
    }

    pub fn source_dimensions(&self) -> (u32, u32) {
        self.source_dimensions
    }
}

pub struct ImageRenderer;

impl ImageRenderer {
    pub fn render(
        frame: &mut Frame,
        area: Rect,
        state: &mut ImageRenderState,
    ) {
        let widget = StatefulImage::new().resize(Resize::Fit(None));

        // NOTE(victor): ratatui-image requires blocking lock here
        // because render is synchronous. Consider async pre-encoding.
        if let Ok(mut protocol) = state.protocol.try_lock() {
            frame.render_stateful_widget(widget, area, &mut *protocol);
        }
    }

    pub fn calculate_display_rows(
        image_width: u32,
        image_height: u32,
        available_cols: u16,
    ) -> u16 {
        let caps = TerminalCapabilities::get();
        let (font_width, font_height) = caps.font_size();

        let pixel_width = available_cols as u32 * font_width as u32;
        let scale = (pixel_width as f64) / (image_width as f64);
        let scaled_height = (image_height as f64 * scale) as u32;

        let rows = (scaled_height / font_height as u32) as u16;
        rows.max(1)
    }
}
```

#### Step 1.3: Create Image History Cell

**File**: `codex-rs/tui/src/history_cell_image.rs` (new)

```rust
use crate::history_cell::{HistoryCell, HistoryCellId};
use crate::image_renderer::{ImageRenderState, ImageRenderer};
use image::DynamicImage;
use ratatui::layout::Rect;
use ratatui::Frame;
use std::sync::Arc;
use tokio::sync::RwLock;

pub struct ImageHistoryCell {
    id: HistoryCellId,
    alt_text: String,
    render_state: Arc<RwLock<Option<ImageRenderState>>>,
    loading: bool,
    error: Option<String>,
}

impl ImageHistoryCell {
    pub fn new(id: HistoryCellId, alt_text: String) -> Self {
        Self {
            id,
            alt_text,
            render_state: Arc::new(RwLock::new(None)),
            loading: true,
            error: None,
        }
    }

    pub fn set_image(&mut self, image: DynamicImage) {
        let state = ImageRenderState::new(image);
        // NOTE(victor): Using blocking_write here is acceptable during cell creation
        *self.render_state.blocking_write() = Some(state);
        self.loading = false;
    }

    pub fn set_error(&mut self, error: String) {
        self.error = Some(error);
        self.loading = false;
    }

    pub fn is_ready(&self) -> bool {
        !self.loading && self.error.is_none()
    }
}

impl HistoryCell for ImageHistoryCell {
    fn id(&self) -> HistoryCellId {
        self.id
    }

    fn display_lines(&self, width: u16) -> Vec<String> {
        if self.loading {
            return vec![format!("[Loading image: {}]", self.alt_text)];
        }

        if let Some(ref err) = self.error {
            return vec![format!("[Image error: {}]", err)];
        }

        let state = self.render_state.blocking_read();
        if let Some(ref render_state) = *state {
            let (img_w, img_h) = render_state.source_dimensions();
            let rows = ImageRenderer::calculate_display_rows(img_w, img_h, width);
            // Return empty lines as placeholders - actual rendering happens in render()
            vec!["".to_string(); rows as usize]
        } else {
            vec![format!("[Image: {}]", self.alt_text)]
        }
    }

    fn render(&self, frame: &mut Frame, area: Rect) {
        if !self.is_ready() {
            return;
        }

        let mut state = self.render_state.blocking_write();
        if let Some(ref mut render_state) = *state {
            ImageRenderer::render(frame, area, render_state);
        }
    }
}
```

### Phase 2: Markdown Integration (Day 2-3)

#### Step 2.1: Modify Markdown Renderer

**File**: `codex-rs/tui/src/markdown_render.rs`

Add to imports:
```rust
use crate::image_loader::ImageLoader;
```

Add state field to `MarkdownRenderer`:
```rust
pub struct MarkdownRenderer {
    // ... existing fields ...
    pending_images: Vec<PendingImage>,
}

struct PendingImage {
    url: String,
    alt_text: String,
    title: Option<String>,
}
```

Modify `start_tag` handler:
```rust
Tag::Image { link_type: _, dest_url, title, id: _ } => {
    self.current_image = Some(PendingImage {
        url: dest_url.to_string(),
        alt_text: String::new(),
        title: title.map(|t| t.to_string()),
    });
}
```

Modify `end_tag` handler:
```rust
TagEnd::Image => {
    if let Some(mut img) = self.current_image.take() {
        // Collect accumulated text as alt_text
        img.alt_text = self.current_text.drain(..).collect();
        self.pending_images.push(img);

        // Emit placeholder that will be replaced with ImageHistoryCell
        self.emit_image_placeholder(&img);
    }
}
```

Add helper method:
```rust
fn emit_image_placeholder(&mut self, img: &PendingImage) {
    let alt = if img.alt_text.is_empty() {
        "image"
    } else {
        &img.alt_text
    };

    // For inline markdown rendering, emit a marker
    // The ChatWidget will detect this and spawn async image loading
    self.output.push_str(&format!("\x00IMG:{}\x00", img.url));
}
```

#### Step 2.2: Create Async Image Loader

**File**: `codex-rs/tui/src/image_loader.rs` (new)

```rust
use image::{DynamicImage, ImageReader};
use std::io::Cursor;
use std::path::Path;
use tokio::fs;
use url::Url;

#[derive(Debug)]
pub enum ImageSource {
    Url(String),
    File(String),
    Base64(String),
}

impl ImageSource {
    pub fn parse(src: &str) -> Self {
        if src.starts_with("data:image/") {
            if let Some(base64_start) = src.find("base64,") {
                return Self::Base64(src[base64_start + 7..].to_string());
            }
        }

        if let Ok(url) = Url::parse(src) {
            if url.scheme() == "file" {
                return Self::File(url.path().to_string());
            }
            return Self::Url(src.to_string());
        }

        // Assume local file path
        Self::File(src.to_string())
    }
}

pub struct ImageLoader;

impl ImageLoader {
    pub async fn load(source: &ImageSource) -> Result<DynamicImage, ImageLoadError> {
        match source {
            ImageSource::Url(url) => Self::load_url(url).await,
            ImageSource::File(path) => Self::load_file(path).await,
            ImageSource::Base64(data) => Self::load_base64(data),
        }
    }

    async fn load_url(url: &str) -> Result<DynamicImage, ImageLoadError> {
        let response = reqwest::get(url)
            .await
            .map_err(|e| ImageLoadError::Network(e.to_string()))?;

        if !response.status().is_success() {
            return Err(ImageLoadError::Network(format!(
                "HTTP {}", response.status()
            )));
        }

        let bytes = response
            .bytes()
            .await
            .map_err(|e| ImageLoadError::Network(e.to_string()))?;

        Self::decode_bytes(&bytes)
    }

    async fn load_file(path: &str) -> Result<DynamicImage, ImageLoadError> {
        let bytes = fs::read(path)
            .await
            .map_err(|e| ImageLoadError::Io(e.to_string()))?;

        Self::decode_bytes(&bytes)
    }

    fn load_base64(data: &str) -> Result<DynamicImage, ImageLoadError> {
        use base64::Engine;
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(data)
            .map_err(|e| ImageLoadError::Decode(e.to_string()))?;

        Self::decode_bytes(&bytes)
    }

    fn decode_bytes(bytes: &[u8]) -> Result<DynamicImage, ImageLoadError> {
        let reader = ImageReader::new(Cursor::new(bytes))
            .with_guessed_format()
            .map_err(|e| ImageLoadError::Decode(e.to_string()))?;

        reader
            .decode()
            .map_err(|e| ImageLoadError::Decode(e.to_string()))
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ImageLoadError {
    #[error("Network error: {0}")]
    Network(String),
    #[error("IO error: {0}")]
    Io(String),
    #[error("Decode error: {0}")]
    Decode(String),
}
```

### Phase 3: ChatWidget Integration (Day 3-4)

#### Step 3.1: Modify ChatWidget to Handle Images

**File**: `codex-rs/tui/src/chatwidget/mod.rs`

Add image handling to the render loop:

```rust
impl ChatWidget {
    fn render_history_cell(
        &mut self,
        frame: &mut Frame,
        cell: &dyn HistoryCell,
        area: Rect,
    ) {
        // Check if cell is an ImageHistoryCell
        if let Some(img_cell) = cell.as_any().downcast_ref::<ImageHistoryCell>() {
            img_cell.render(frame, area);
        } else {
            // Existing text-based rendering
            self.render_text_cell(frame, cell, area);
        }
    }

    fn spawn_image_load(&self, url: String, cell_id: HistoryCellId) {
        let tx = self.event_tx.clone();

        tokio::spawn(async move {
            let source = ImageSource::parse(&url);
            match ImageLoader::load(&source).await {
                Ok(image) => {
                    let _ = tx.send(TuiEvent::ImageLoaded {
                        cell_id,
                        image,
                    }).await;
                }
                Err(e) => {
                    let _ = tx.send(TuiEvent::ImageError {
                        cell_id,
                        error: e.to_string(),
                    }).await;
                }
            }
        });
    }
}
```

#### Step 3.2: Add TUI Events for Image Loading

**File**: `codex-rs/tui/src/app.rs`

Add new event variants:
```rust
pub enum TuiEvent {
    // ... existing variants ...
    ImageLoaded {
        cell_id: HistoryCellId,
        image: DynamicImage,
    },
    ImageError {
        cell_id: HistoryCellId,
        error: String,
    },
}
```

Add event handlers in the main loop:
```rust
TuiEvent::ImageLoaded { cell_id, image } => {
    if let Some(cell) = self.history.get_cell_mut(cell_id) {
        if let Some(img_cell) = cell.as_any_mut().downcast_mut::<ImageHistoryCell>() {
            img_cell.set_image(image);
        }
    }
    self.needs_redraw = true;
}

TuiEvent::ImageError { cell_id, error } => {
    if let Some(cell) = self.history.get_cell_mut(cell_id) {
        if let Some(img_cell) = cell.as_any_mut().downcast_mut::<ImageHistoryCell>() {
            img_cell.set_error(error);
        }
    }
    self.needs_redraw = true;
}
```

---

## 5. File-by-File Changes Summary

### New Files

| File | Purpose |
|------|---------|
| `codex-rs/tui/src/terminal_capabilities.rs` | Terminal protocol detection singleton |
| `codex-rs/tui/src/image_renderer.rs` | Image rendering abstraction |
| `codex-rs/tui/src/image_loader.rs` | Async image fetching (URL/file/base64) |
| `codex-rs/tui/src/history_cell_image.rs` | ImageHistoryCell implementation |

### Modified Files

| File | Changes |
|------|---------|
| `codex-rs/tui/Cargo.toml` | Add ratatui-image, icy_sixel dependencies |
| `codex-rs/tui/src/lib.rs` | Export new modules |
| `codex-rs/tui/src/markdown_render.rs` | Handle Tag::Image, emit placeholders |
| `codex-rs/tui/src/app.rs` | Add ImageLoaded/ImageError events |
| `codex-rs/tui/src/chatwidget/mod.rs` | Spawn async image loads, render images |
| `codex-rs/tui/src/history_cell.rs` | Add `as_any()` method to trait |

---

## 6. Quality Optimizations

### From Yazi Research

#### 6.1 Async Image Pipeline
```rust
// Pre-decode images in background task pool
let image = tokio::task::spawn_blocking(move || {
    ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()?
        .decode()
}).await??;
```

#### 6.2 Smart Format Selection for Sixel
```rust
fn should_use_png(image: &DynamicImage) -> bool {
    // PNG for alpha, JPEG for opaque (smaller payload)
    image.color().has_alpha()
}
```

#### 6.3 Configurable Resize Filter
```rust
pub enum ResizeQuality {
    Fast,      // Nearest neighbor
    Balanced,  // CatmullRom
    High,      // Lanczos3
}

impl ResizeQuality {
    fn filter(&self) -> image::imageops::FilterType {
        match self {
            Self::Fast => FilterType::Nearest,
            Self::Balanced => FilterType::CatmullRom,
            Self::High => FilterType::Lanczos3,
        }
    }
}
```

#### 6.4 Memory Limits
```rust
const MAX_IMAGE_DIMENSION: u32 = 4096;
const MAX_IMAGE_BYTES: usize = 50 * 1024 * 1024; // 50MB

fn validate_image(image: &DynamicImage) -> Result<(), ImageLoadError> {
    if image.width() > MAX_IMAGE_DIMENSION || image.height() > MAX_IMAGE_DIMENSION {
        return Err(ImageLoadError::TooLarge);
    }
    Ok(())
}
```

### From Viuer Research

#### 6.5 SSH/Remote Detection for Kitty
```rust
fn is_remote_session() -> bool {
    std::env::var("SSH_CLIENT").is_ok() || std::env::var("SSH_TTY").is_ok()
}

// Kitty remote mode uses escape codes only (no temp files)
let kitty_mode = if is_remote_session() {
    KittyMode::Remote
} else {
    KittyMode::Local
};
```

#### 6.6 Truecolor Detection
```rust
fn supports_truecolor() -> bool {
    std::env::var("COLORTERM")
        .map(|v| v == "truecolor" || v == "24bit")
        .unwrap_or(false)
}
```

### From ratatui-image Research

#### 6.7 Hash-Based Change Detection
```rust
// StatefulProtocol automatically caches encoded data
// Re-encoding only happens when image hash or dimensions change
let mut protocol = picker.new_resize_protocol(image);
// Subsequent renders reuse cached encoding
```

#### 6.8 tmux Passthrough
```rust
fn wrap_for_tmux(escape_seq: &str) -> String {
    if std::env::var("TMUX").is_ok() {
        format!("\x1bPtmux;\x1b{}\x1b\\", escape_seq.replace('\x1b', "\x1b\x1b"))
    } else {
        escape_seq.to_string()
    }
}
```

---

## 7. Testing Strategy

### Unit Tests

```rust
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_image_source_parsing() {
        assert!(matches!(
            ImageSource::parse("https://example.com/img.png"),
            ImageSource::Url(_)
        ));
        assert!(matches!(
            ImageSource::parse("/path/to/image.png"),
            ImageSource::File(_)
        ));
        assert!(matches!(
            ImageSource::parse("data:image/png;base64,iVBORw0KGgo="),
            ImageSource::Base64(_)
        ));
    }

    #[test]
    fn test_display_rows_calculation() {
        // 800x600 image in 80-column terminal with 8x16 font
        let rows = ImageRenderer::calculate_display_rows(800, 600, 80);
        // 80 cols * 8px = 640px width
        // Scale: 640/800 = 0.8
        // Scaled height: 600 * 0.8 = 480px
        // Rows: 480 / 16 = 30
        assert_eq!(rows, 30);
    }

    #[tokio::test]
    async fn test_load_local_file() {
        let test_image = create_test_png();
        let result = ImageLoader::load(&ImageSource::File(test_image.path())).await;
        assert!(result.is_ok());
    }
}
```

### Integration Tests

```rust
#[tokio::test]
async fn test_image_in_markdown() {
    let markdown = "Here is an image:\n\n![Alt text](test.png)\n\nMore text.";
    let renderer = MarkdownRenderer::new();
    let output = renderer.render(markdown);

    assert!(output.contains("\x00IMG:test.png\x00"));
}

#[test]
fn test_terminal_capability_detection() {
    // Mock terminal environment
    std::env::set_var("TERM_PROGRAM", "iTerm.app");
    let caps = TerminalCapabilities::get();

    assert!(caps.supports_graphics());
}
```

### Manual Testing Matrix

| Terminal | Protocol | Test Command |
|----------|----------|--------------|
| Kitty | Kitty Graphics | `TERM=xterm-kitty codex chat "show me a cat image"` |
| iTerm2 | iTerm2 Inline | `codex chat "display test.png"` |
| WezTerm | iTerm2/Sixel | `codex chat "render https://example.com/img.jpg"` |
| foot | Sixel | `codex chat "show image"` |
| xterm | Halfblocks | `TERM=xterm codex chat "display image"` |
| tmux | Passthrough | `tmux; codex chat "show image"` |

### Performance Benchmarks

```rust
#[bench]
fn bench_image_decode(b: &mut Bencher) {
    let bytes = include_bytes!("../test_fixtures/1080p.png");
    b.iter(|| {
        ImageReader::new(Cursor::new(bytes))
            .with_guessed_format()
            .unwrap()
            .decode()
            .unwrap()
    });
}

#[bench]
fn bench_sixel_encode(b: &mut Bencher) {
    let image = load_test_image();
    b.iter(|| {
        encode_sixel(&image)
    });
}
```

---

## 8. Edge Cases and Fallbacks

### Edge Case Matrix

| Scenario | Detection | Handling |
|----------|-----------|----------|
| No graphics support | `ProtocolType::Halfblocks` | Render with Unicode block characters |
| SSH session | `SSH_CLIENT` env var | Use Kitty remote mode (no temp files) |
| tmux without passthrough | Query fails | Fall back to halfblocks |
| Broken image URL | HTTP error / decode failure | Display `[Image error: ...]` |
| Oversized image | Dimension check | Reject with error message |
| Animated GIF | Format detection | Render first frame only |
| SVG | MIME type check | Convert to PNG via resvg |
| Transparent PNG | Alpha channel check | Use PNG encoding (not JPEG) |
| Slow network | Timeout (30s) | Show loading state, then error |
| Base64 inline image | `data:` prefix | Decode directly |

### Fallback Chain

```rust
pub fn select_protocol(caps: &TerminalCapabilities) -> Protocol {
    // Priority order from best to most compatible
    match caps.protocol_type() {
        ProtocolType::Kitty => Protocol::Kitty,
        ProtocolType::Iterm2 => Protocol::Iterm2,
        ProtocolType::Sixel => Protocol::Sixel,
        _ => Protocol::Halfblocks,
    }
}
```

### Graceful Degradation

```rust
impl ImageHistoryCell {
    fn render_fallback(&self, frame: &mut Frame, area: Rect) {
        let text = if self.loading {
            format!("[Loading: {}]", self.alt_text)
        } else if let Some(ref err) = self.error {
            format!("[Image failed: {}]", err)
        } else {
            format!("[Image: {}]", self.alt_text)
        };

        let paragraph = Paragraph::new(text)
            .style(Style::default().fg(Color::DarkGray));
        frame.render_widget(paragraph, area);
    }
}
```

### Configuration Options

Add to codex config file:
```toml
[tui.images]
enabled = true
max_width = 120      # columns
max_height = 40      # rows
quality = "balanced" # fast | balanced | high
fallback = "halfblocks" # halfblocks | text | none
timeout_secs = 30
```

---

## 9. Implementation Checklist

- [ ] Add dependencies to `Cargo.toml`
- [ ] Create `terminal_capabilities.rs`
- [ ] Create `image_renderer.rs`
- [ ] Create `image_loader.rs`
- [ ] Create `history_cell_image.rs`
- [ ] Modify `markdown_render.rs` for Tag::Image
- [ ] Add `as_any()` to HistoryCell trait
- [ ] Add TuiEvent variants for image loading
- [ ] Integrate image rendering in ChatWidget
- [ ] Add configuration options
- [ ] Write unit tests
- [ ] Write integration tests
- [ ] Test on Kitty, iTerm2, WezTerm, foot, xterm
- [ ] Test tmux passthrough
- [ ] Test SSH remote sessions
- [ ] Performance benchmarks
- [ ] Documentation

---

## 10. References

- ratatui-image: https://github.com/benjajaja/ratatui-image
- Yazi image preview: https://github.com/sxyazi/yazi
- Viuer library: https://github.com/atanunq/viuer
- Kitty Graphics Protocol: https://sw.kovidgoyal.net/kitty/graphics-protocol/
- Sixel specification: https://vt100.net/docs/vt3xx-gp/chapter14.html
- iTerm2 Inline Images: https://iterm2.com/documentation-images.html
