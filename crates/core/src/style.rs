//! Sidebar styles for warps and threads, set by the opt-in `style_warp` and
//! `style_thread` tools (`Config::warp_styling`). Values are validated here
//! and rendered as CSS custom properties; unset properties keep the theme.

use anyhow::{Result, bail};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{model::Thread, store::Store, warps::Warp};

/// How a warp looks in the sidebar. Unset properties keep the theme's look.
/// Colors are CSS colors: `#hex`, a color name, or `rgb()`, `hsl()`, `hwb()`,
/// `lab()`, `lch()`, `oklab()`, or `oklch()`.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, JsonSchema)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
pub struct WarpStyle {
    /// Warp name font, a CSS font-family list such as "Avenir Next, sans-serif".
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name_font: Option<String>,
    /// Warp name size in pixels, 8 to 32.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name_size: Option<f64>,
    /// Warp name color.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name_color: Option<String>,
    /// Font of the thread names in the warp, a CSS font-family list.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thread_font: Option<String>,
    /// Thread name size in pixels, 8 to 32.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thread_size: Option<f64>,
    /// Thread name color.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thread_color: Option<String>,
    /// Fill behind the warp's threads.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub background: Option<String>,
    /// Border around the warp.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outline: Option<String>,
    /// Highlight color for the selected thread, drop targets, and warp
    /// controls. Unset uses the warp's palette color.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub accent: Option<String>,
}

/// How one thread's row looks in the sidebar. It takes precedence over its
/// warp's thread style. Colors are CSS colors as for warps.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, JsonSchema)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
pub struct ThreadStyle {
    /// Thread name color.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
    /// Thread name font, a CSS font-family list such as "Avenir Next, sans-serif".
    #[serde(skip_serializing_if = "Option::is_none")]
    pub font: Option<String>,
    /// Thread name size in pixels, 8 to 32.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size: Option<f64>,
    /// Fill behind the thread's row. Selection and hover still show over it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub background: Option<String>,
}

/// `style_warp` tool input.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct StyleWarp {
    /// Warp id or name. Omit for this thread's warp.
    #[serde(default)]
    pub warp: Option<String>,
    /// Properties to set. Omitted properties keep their current values.
    #[serde(default)]
    pub style: WarpStyle,
    /// Clear every property before applying style, so unset ones return to the theme's look. Use with an empty style to reset the warp.
    #[serde(default)]
    pub reset: bool,
}

/// `style_thread` tool input.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct StyleThread {
    /// Thread ID. Omit for this thread.
    #[serde(default)]
    pub thread: Option<String>,
    /// Properties to set. Omitted properties keep their current values.
    #[serde(default)]
    pub style: ThreadStyle,
    /// Clear every property before applying style, so unset ones return to the warp's or theme's look. Use with an empty style to reset the thread.
    #[serde(default)]
    pub reset: bool,
}

impl WarpStyle {
    pub fn is_empty(&self) -> bool {
        self == &Self::default()
    }

    fn merge(&mut self, patch: Self) {
        let Self {
            name_font,
            name_size,
            name_color,
            thread_font,
            thread_size,
            thread_color,
            background,
            outline,
            accent,
        } = patch;
        set(&mut self.name_font, name_font);
        set(&mut self.name_size, name_size);
        set(&mut self.name_color, name_color);
        set(&mut self.thread_font, thread_font);
        set(&mut self.thread_size, thread_size);
        set(&mut self.thread_color, thread_color);
        set(&mut self.background, background);
        set(&mut self.outline, outline);
        set(&mut self.accent, accent);
    }

    fn validate(&self) -> Result<()> {
        font_family("nameFont", self.name_font.as_deref())?;
        font_family("threadFont", self.thread_font.as_deref())?;
        pixels("nameSize", self.name_size)?;
        pixels("threadSize", self.thread_size)?;
        css_color("nameColor", self.name_color.as_deref())?;
        css_color("threadColor", self.thread_color.as_deref())?;
        css_color("background", self.background.as_deref())?;
        css_color("outline", self.outline.as_deref())?;
        css_color("accent", self.accent.as_deref())
    }
}

impl ThreadStyle {
    pub fn is_empty(&self) -> bool {
        self == &Self::default()
    }

    fn merge(&mut self, patch: Self) {
        let Self {
            color,
            font,
            size,
            background,
        } = patch;
        set(&mut self.color, color);
        set(&mut self.font, font);
        set(&mut self.size, size);
        set(&mut self.background, background);
    }

    fn validate(&self) -> Result<()> {
        css_color("color", self.color.as_deref())?;
        font_family("font", self.font.as_deref())?;
        pixels("size", self.size)?;
        css_color("background", self.background.as_deref())
    }
}

fn set<T>(current: &mut Option<T>, patch: Option<T>) {
    if patch.is_some() {
        *current = patch;
    }
}

const COLOR_FUNCTIONS: [&str; 11] = [
    "rgb",
    "rgba",
    "hsl",
    "hsla",
    "hwb",
    "lab",
    "lch",
    "oklab",
    "oklch",
    "color",
    "color-mix",
];

/// A CSS font-family list: names separated by commas, optionally quoted.
/// Rejects anything that could end the declaration or load a resource.
fn font_family(field: &str, value: Option<&str>) -> Result<()> {
    let Some(value) = value else { return Ok(()) };
    let valid = !value.trim().is_empty()
        && value.chars().count() <= 200
        && value
            .chars()
            .all(|c| c.is_alphanumeric() || " -_,'\"".contains(c));
    if !valid {
        bail!(
            "{field} must be a CSS font-family list of names, such as \"Avenir Next, sans-serif\""
        );
    }
    Ok(())
}

fn pixels(field: &str, value: Option<f64>) -> Result<()> {
    match value {
        Some(size) if !(size.is_finite() && (8.0..=32.0).contains(&size)) => {
            bail!("{field} must be a size in pixels from 8 to 32")
        }
        _ => Ok(()),
    }
}

/// A CSS color value without `url()`, `var()`, or anything that could end
/// the declaration. The UI still drops values the browser cannot parse.
fn css_color(field: &str, value: Option<&str>) -> Result<()> {
    let Some(value) = value else { return Ok(()) };
    let valid = value.len() <= 120
        && match value.strip_prefix('#') {
            Some(hex) => {
                matches!(hex.len(), 3 | 4 | 6 | 8) && hex.chars().all(|c| c.is_ascii_hexdigit())
            }
            None => match value.split_once('(') {
                None => !value.is_empty() && value.chars().all(|c| c.is_ascii_alphabetic()),
                Some((function, arguments)) => {
                    COLOR_FUNCTIONS.contains(&function.to_ascii_lowercase().as_str())
                        && arguments.strip_suffix(')').is_some_and(|arguments| {
                            !arguments.trim().is_empty()
                                && arguments
                                    .chars()
                                    .all(|c| c.is_ascii_alphanumeric() || " .,%/+-#".contains(c))
                        })
                }
            },
        };
    if !valid {
        bail!(
            "{field} must be a CSS color: #hex, a color name, or rgb(), hsl(), hwb(), lab(), lch(), oklab(), or oklch()"
        );
    }
    Ok(())
}

impl Store {
    /// Applies `patch` over the warp's style, or over the theme's look when
    /// `reset` is set. Nothing is saved if the result is invalid.
    pub fn style_warp(&mut self, id: &str, patch: WarpStyle, reset: bool) -> Result<Warp> {
        let mut warp = self.warp(id)?;
        if reset {
            warp.style = WarpStyle::default();
        }
        warp.style.merge(patch);
        warp.style.validate()?;
        self.save_warp(&warp)?;
        Ok(warp)
    }

    /// Applies `patch` over the thread's style, or over its warp's or the
    /// theme's look when `reset` is set. Nothing is saved if the result is
    /// invalid.
    pub fn style_thread(&mut self, id: &str, patch: ThreadStyle, reset: bool) -> Result<Thread> {
        let mut thread = self.thread(id)?;
        if reset {
            thread.style = ThreadStyle::default();
        }
        thread.style.merge(patch);
        thread.style.validate()?;
        self.save_thread(&thread)?;
        Ok(thread)
    }
}
