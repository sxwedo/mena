//! Mena configuration loaded from `~/.config/mena/config.toml`.

use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::str::FromStr;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Deserializer, Serialize, Serializer, de};

const DEFAULT_CONFIG_TEMPLATE: &str = "\
# mena configuration (~/.config/mena/config.toml)
#
# Custom agents use exact executable names plus optional argv markers.
# Resume is native argv, never a shell command. Every resume definition must
# contain a {session} placeholder.
#
# [agent.custom.my_agent]
# executables = [\"my-agent\", \"my-agent.exe\"]
# command_contains = [\"--agent-mode\"]
# resume = [\"my-agent\", \"resume\", \"{session}\"]
#
# Session detail colors accept ANSI names, ansi:0 through ansi:255, or #RRGGBB.
# Every value below is optional; these commented values document the defaults.
#
# [ui.session_detail.colors]
# border = \"#7ca7d9\"
# popup_title = \"#e1e6eb\"
# metadata_key = \"#7ca7d9\"
# metadata_value = \"#a8b0ba\"
# conversation_header = \"#7ca7d9\"
# empty_text = \"#737d89\"
# status_success = \"#86b98c\"
# status_error = \"#d97b84\"
# footer_key = \"#7ca7d9\"
# footer_text = \"#a8b0ba\"
# footer_separator = \"#343d49\"
# user_header = \"#d3aa6e\"
# user_content = \"#e1e6eb\"
# assistant_header = \"#7ca7d9\"
# assistant_content = \"#e1e6eb\"
# skill_header = \"#a99bcb\"
# skill_content = \"#a8b0ba\"
# tool_call_header = \"#79b8c7\"
# tool_call_content = \"#a8b0ba\"
# tool_result_header = \"#79b8c7\"
# tool_result_content = \"#a8b0ba\"
# system_header = \"#737d89\"
# system_content = \"#737d89\"
# error_header = \"#d97b84\"
# error_content = \"#d97b84\"
";

/// Top-level mena configuration.
#[derive(Debug, Default, Clone, Deserialize, Serialize)]
pub struct Settings {
    #[serde(default)]
    pub agent: AgentSettings,
    #[serde(default, skip_serializing_if = "UiSettings::is_default")]
    pub ui: UiSettings,
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct UiSettings {
    #[serde(default)]
    pub session_detail: SessionDetailSettings,
}

impl UiSettings {
    fn is_default(&self) -> bool {
        self == &Self::default()
    }
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct SessionDetailSettings {
    #[serde(default)]
    pub colors: SessionDetailColorSettings,
}

macro_rules! define_detail_colors {
    ($( $field:ident : ($r:expr, $g:expr, $b:expr) ),+ $(,)?) => {
        /// `[ui.session_detail.colors]` configuration.
        #[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
        #[serde(default)]
        pub struct SessionDetailColorSettings { $(pub $field: ConfigColor,)+ }
        impl Default for SessionDetailColorSettings {
            fn default() -> Self { Self { $($field: ConfigColor::Rgb($r, $g, $b),)+ } }
        }
    };
}

define_detail_colors!(
    border: (0x7c, 0xa7, 0xd9),
    popup_title: (0xe1, 0xe6, 0xeb),
    metadata_key: (0x7c, 0xa7, 0xd9),
    metadata_value: (0xa8, 0xb0, 0xba),
    conversation_header: (0x7c, 0xa7, 0xd9),
    empty_text: (0x73, 0x7d, 0x89),
    status_success: (0x86, 0xb9, 0x8c),
    status_error: (0xd9, 0x7b, 0x84),
    footer_key: (0x7c, 0xa7, 0xd9),
    footer_text: (0xa8, 0xb0, 0xba),
    footer_separator: (0x34, 0x3d, 0x49),
    user_header: (0xd3, 0xaa, 0x6e),
    user_content: (0xe1, 0xe6, 0xeb),
    assistant_header: (0x7c, 0xa7, 0xd9),
    assistant_content: (0xe1, 0xe6, 0xeb),
    skill_header: (0xa9, 0x9b, 0xcb),
    skill_content: (0xa8, 0xb0, 0xba),
    tool_call_header: (0x79, 0xb8, 0xc7),
    tool_call_content: (0xa8, 0xb0, 0xba),
    tool_result_header: (0x79, 0xb8, 0xc7),
    tool_result_content: (0xa8, 0xb0, 0xba),
    system_header: (0x73, 0x7d, 0x89),
    system_content: (0x73, 0x7d, 0x89),
    error_header: (0xd9, 0x7b, 0x84),
    error_content: (0xd9, 0x7b, 0x84),
);

macro_rules! define_colors {
    ($($var:ident => $name:literal),+ $(,)?) => {
        /// A terminal color accepted by mena configuration.
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        pub enum ConfigColor { $($var,)+ Indexed(u8), Rgb(u8, u8, u8) }
        const NAMED_COLORS: &[(&str, ConfigColor)] = &[
            $(($name, ConfigColor::$var),)+
            ("default", ConfigColor::Reset), ("grey", ConfigColor::Gray), ("dark-grey", ConfigColor::DarkGray),
        ];
        impl ConfigColor {
            #[must_use]
            pub(crate) const fn to_ratatui(self) -> ratatui::style::Color {
                use ratatui::style::Color;
                match self {
                    $(Self::$var => Color::$var,)+
                    Self::Indexed(i) => Color::Indexed(i),
                    Self::Rgb(r, g, b) => Color::Rgb(r, g, b),
                }
            }
        }
    };
}

define_colors!(
    Reset => "reset", Black => "black", Red => "red", Green => "green", Yellow => "yellow",
    Blue => "blue", Magenta => "magenta", Cyan => "cyan", Gray => "gray", DarkGray => "dark-gray",
    LightRed => "light-red", LightGreen => "light-green", LightYellow => "light-yellow",
    LightBlue => "light-blue", LightMagenta => "light-magenta", LightCyan => "light-cyan", White => "white"
);

impl FromStr for ConfigColor {
    type Err = String;

    fn from_str(value: &str) -> std::result::Result<Self, Self::Err> {
        let norm = value.trim().to_ascii_lowercase().replace('_', "-");
        if let Some((_, c)) = NAMED_COLORS.iter().find(|(n, _)| *n == norm) {
            return Ok(*c);
        }
        if let Some(i) = norm
            .strip_prefix("ansi:")
            .or_else(|| norm.strip_prefix("indexed:"))
        {
            return i
                .parse::<u8>()
                .map(Self::Indexed)
                .map_err(|_| invalid_color(value));
        }
        if let Some(hex) = norm.strip_prefix('#')
            && hex.len() == 6
            && hex.is_ascii()
        {
            let r = u8::from_str_radix(&hex[0..2], 16).map_err(|_| invalid_color(value))?;
            let g = u8::from_str_radix(&hex[2..4], 16).map_err(|_| invalid_color(value))?;
            let b = u8::from_str_radix(&hex[4..6], 16).map_err(|_| invalid_color(value))?;
            return Ok(Self::Rgb(r, g, b));
        }
        Err(invalid_color(value))
    }
}

fn invalid_color(value: &str) -> String {
    format!("unsupported color `{value}`; use an ANSI name, ansi:0..255, or a #RRGGBB value")
}

impl fmt::Display for ConfigColor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Indexed(i) => write!(f, "ansi:{i}"),
            Self::Rgb(r, g, b) => write!(f, "#{r:02x}{g:02x}{b:02x}"),
            _ => f.write_str(
                NAMED_COLORS
                    .iter()
                    .find_map(|(n, c)| (c == self).then_some(*n))
                    .unwrap_or("reset"),
            ),
        }
    }
}

impl Serialize for ConfigColor {
    fn serialize<S: Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        s.serialize_str(&self.to_string())
    }
}

impl<'de> Deserialize<'de> for ConfigColor {
    fn deserialize<D: Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        String::deserialize(d)?.parse().map_err(de::Error::custom)
    }
}

/// `[agent]` configuration section.
#[derive(Debug, Default, Clone, Deserialize, Serialize)]
pub struct AgentSettings {
    #[serde(default)]
    pub custom: BTreeMap<String, CustomAgentSettings>,
}

/// One custom developer-agent process recognizer.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct CustomAgentSettings {
    #[serde(default)]
    pub executables: Vec<String>,
    #[serde(default)]
    pub command_contains: Vec<String>,
    #[serde(default)]
    pub resume: Vec<String>,
}

impl Settings {
    /// Load settings, returning defaults when the config file is absent.
    ///
    /// # Errors
    ///
    /// Returns an error when the file exists but cannot be read or parsed.
    pub fn load() -> Result<Self> {
        let path = config_path();
        let contents = match fs::read_to_string(&path) {
            Ok(c) => c,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(e) => return Err(e).with_context(|| format!("failed to read {}", path.display())),
        };
        toml::from_str(&contents).with_context(|| format!("failed to parse {}", path.display()))
    }
}

#[must_use]
pub fn config_dir() -> PathBuf {
    std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| dirs::home_dir().map(|h| h.join(".config")))
        .unwrap_or_else(|| PathBuf::from("."))
        .join("mena")
}

#[must_use]
pub fn config_path() -> PathBuf {
    config_dir().join("config.toml")
}

/// Create the default configuration file with restrictive permissions.
///
/// # Errors
///
/// Returns an error if the destination exists or the private configuration file
/// cannot be created.
pub fn ensure_default_config() -> Result<PathBuf> {
    let path = config_path();
    if path.exists() {
        bail!("config file already exists: {}", path.display());
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("failed to create {}", parent.display()))?;
    }
    write_private(&path, DEFAULT_CONFIG_TEMPLATE)?;
    Ok(path)
}

#[cfg(unix)]
fn write_private(path: &Path, contents: &str) -> Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    let mut f = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .with_context(|| format!("failed to create {}", path.display()))?;
    f.write_all(contents.as_bytes())
        .with_context(|| format!("failed to write {}", path.display()))
}

#[cfg(not(unix))]
fn write_private(path: &Path, contents: &str) -> Result<()> {
    fs::write(path, contents).with_context(|| format!("failed to write {}", path.display()))
}

#[cfg(test)]
mod tests;
