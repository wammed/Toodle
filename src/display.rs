use cosmic::cctk::sctk::reexports::client::protocol::wl_output::WlOutput;
use std::process::Command;
use tracing::warn;

#[derive(Debug, Clone, PartialEq)]
pub struct OutputEntry<O = WlOutput> {
    pub name: Option<String>,
    pub output: O,
    pub logical_size: Option<(u32, u32)>,
    pub logical_position: Option<(i32, i32)>,
    pub scale_factor: Option<f64>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ResolvedOutput<O = WlOutput> {
    Active {
        output: Option<O>,
        logical_size: (u32, u32),
    },
    Specific {
        name: String,
        output: O,
        logical_size: (u32, u32),
    },
}

impl<O> ResolvedOutput<O> {
    pub fn logical_size(&self) -> (u32, u32) {
        match self {
            ResolvedOutput::Active { logical_size, .. } => *logical_size,
            ResolvedOutput::Specific { logical_size, .. } => *logical_size,
        }
    }

    pub fn output_name(&self) -> Option<&str> {
        match self {
            ResolvedOutput::Active { .. } => None,
            ResolvedOutput::Specific { name, .. } => Some(name.as_str()),
        }
    }

    pub fn specific_output(&self) -> Option<&O> {
        match self {
            ResolvedOutput::Active { .. } => None,
            ResolvedOutput::Specific { output, .. } => Some(output),
        }
    }

    /// Returns the underlying output handle to bind a layer surface to, if resolved.
    pub fn bound_output(&self) -> Option<&O> {
        match self {
            ResolvedOutput::Active { output, .. } => output.as_ref(),
            ResolvedOutput::Specific { output, .. } => Some(output),
        }
    }
}

#[derive(Debug, Clone)]
pub struct OutputManager<O = WlOutput> {
    outputs: Vec<OutputEntry<O>>,
    fallback_resolution: (u32, u32),
    current_resolved: Option<ResolvedOutput<O>>,
    active_output: Option<O>,
}

impl<O: Clone + PartialEq> OutputManager<O> {
    pub fn new(fallback_resolution: (u32, u32)) -> Self {
        Self {
            outputs: Vec::new(),
            fallback_resolution,
            current_resolved: None,
            active_output: None,
        }
    }

    pub fn outputs(&self) -> &[OutputEntry<O>] {
        &self.outputs
    }

    pub fn current_resolved(&self) -> Option<&ResolvedOutput<O>> {
        self.current_resolved.as_ref()
    }

    pub fn fallback_resolution(&self) -> (u32, u32) {
        self.fallback_resolution
    }

    pub fn set_fallback_resolution(&mut self, res: (u32, u32)) {
        self.fallback_resolution = res;
    }

    pub fn active_output(&self) -> Option<&O> {
        self.active_output.as_ref()
    }

    pub fn set_active_output(&mut self, output: Option<O>) {
        self.active_output = output;
    }

    pub fn handle_created(&mut self, output: O, name: Option<String>) {
        if let Some(entry) = self.outputs.iter_mut().find(|e| e.output == output) {
            if name.is_some() {
                entry.name = name;
            }
        } else {
            self.outputs.push(OutputEntry {
                name,
                output,
                logical_size: None,
                logical_position: None,
                scale_factor: None,
            });
        }
    }

    pub fn handle_info_update(
        &mut self,
        output: &O,
        name: Option<String>,
        logical_size: Option<(u32, u32)>,
        logical_position: Option<(i32, i32)>,
        scale_factor: Option<f64>,
    ) {
        if let Some(entry) = self.outputs.iter_mut().find(|e| &e.output == output) {
            if name.is_some() {
                entry.name = name;
            }
            if logical_size.is_some() {
                entry.logical_size = logical_size;
            }
            if logical_position.is_some() {
                entry.logical_position = logical_position;
            }
            if scale_factor.is_some() {
                entry.scale_factor = scale_factor;
            }
        } else {
            self.outputs.push(OutputEntry {
                name,
                output: output.clone(),
                logical_size,
                logical_position,
                scale_factor,
            });
        }
    }

    /// Authoritatively determine the active output:
    /// 1. If an explicit primary connector name is provided (e.g. from `cosmic-randr` / compositor configuration),
    ///    find the connected output with that matching connector name.
    /// 2. If no primary name is specified or found, check for the output located at compositor global origin (0, 0)
    ///    via `logical_position`.
    /// 3. If neither applies and an active output was previously designated, retain it if still connected.
    /// 4. Fallback to the first output with a confirmed logical size, or the first connected output.
    pub fn determine_active_output(&self, primary_name: Option<&str>) -> Option<O> {
        // Priority 1: Match connector name with authoritative primary display from cosmic-randr
        if let Some(target) = primary_name {
            let clean_target = clean_display_name(target);
            if !clean_target.is_empty() {
                for entry in &self.outputs {
                    if let Some(name) = &entry.name
                        && clean_display_name(name).eq_ignore_ascii_case(&clean_target)
                    {
                        return Some(entry.output.clone());
                    }
                }
            }
        }

        // Priority 2: Match output located at compositor global origin (0, 0)
        for entry in &self.outputs {
            if entry.logical_position == Some((0, 0)) {
                return Some(entry.output.clone());
            }
        }

        // Priority 3: Retain existing active output if still present
        if let Some(ref active) = self.active_output
            && self.outputs.iter().any(|e| &e.output == active)
        {
            return Some(active.clone());
        }

        // Priority 4: Fallback to first output with confirmed logical size, or first connected output
        self.outputs
            .iter()
            .find(|e| e.logical_size.is_some())
            .map(|e| e.output.clone())
            .or_else(|| self.outputs.first().map(|e| e.output.clone()))
    }

    /// Update and set the active output using authoritative determination.
    pub fn update_active_output(&mut self, primary_name: Option<&str>) {
        let active = self.determine_active_output(primary_name);
        self.set_active_output(active);
    }

    pub fn handle_removed(&mut self, output: &O) {
        if self.active_output.as_ref() == Some(output) {
            self.active_output = None;
        }
        self.outputs.retain(|e| &e.output != output);
    }

    /// Resolve target output based on configuration.
    /// If configured with a name and that output exists in available outputs,
    /// returns `ResolvedOutput::Specific`.
    /// Otherwise, falls back to `ResolvedOutput::Active`.
    pub fn resolve(&self, target_config_name: Option<&str>) -> ResolvedOutput<O> {
        if let Some(target) = target_config_name {
            let clean_target = clean_display_name(target);
            if !clean_target.is_empty() {
                for entry in &self.outputs {
                    if let Some(name) = &entry.name {
                        let clean_entry = clean_display_name(name);
                        if clean_entry.eq_ignore_ascii_case(&clean_target) {
                            let size = entry.logical_size.unwrap_or(self.fallback_resolution);
                            return ResolvedOutput::Specific {
                                name: clean_entry,
                                output: entry.output.clone(),
                                logical_size: size,
                            };
                        }
                    }
                }
            }
        }

        // Active output fallback:
        // 1. If an active output is explicitly designated, bind to it and use its logical size.
        // 2. Otherwise, use the first output that has a known logical size.
        // 3. Otherwise, use the first connected output.
        // 4. Finally, fall back to self.fallback_resolution with no output handle.
        let fallback_entry = self
            .active_output
            .as_ref()
            .and_then(|active| self.outputs.iter().find(|e| &e.output == active))
            .or_else(|| self.outputs.iter().find(|o| o.logical_size.is_some()))
            .or_else(|| self.outputs.first());

        ResolvedOutput::Active {
            output: fallback_entry.map(|e| e.output.clone()),
            logical_size: fallback_entry
                .and_then(|e| e.logical_size)
                .unwrap_or(self.fallback_resolution),
        }
    }

    /// Returns true once the user's preferred output (configured connector name, or primary/(0,0)
    /// when configured as Default) has been reported by the Wayland compositor.
    pub fn is_preferred_output_ready(
        &self,
        target_config_name: Option<&str>,
        primary_name: Option<&str>,
    ) -> bool {
        if let Some(target) = target_config_name {
            let clean_target = clean_display_name(target);
            if !clean_target.is_empty() {
                return matches!(
                    self.resolve(Some(&clean_target)),
                    ResolvedOutput::Specific { .. }
                );
            }
        }

        if let Some(primary) = primary_name {
            let clean_primary = clean_display_name(primary);
            if !clean_primary.is_empty() {
                return self.outputs.iter().any(|e| {
                    e.name
                        .as_deref()
                        .is_some_and(|n| clean_display_name(n).eq_ignore_ascii_case(&clean_primary))
                });
            }
        }

        self.outputs
            .iter()
            .any(|e| e.logical_position == Some((0, 0)))
    }

    /// Update target resolution and return (newly_resolved, changed).
    /// `changed` is true if the output binding or target geometry has changed.
    pub fn update_target(&mut self, target_config_name: Option<&str>) -> (ResolvedOutput<O>, bool) {
        let new_resolved = self.resolve(target_config_name);
        let changed = self.current_resolved.as_ref() != Some(&new_resolved);
        self.current_resolved = Some(new_resolved.clone());
        (new_resolved, changed)
    }

    /// Set current resolved directly (e.g. after recreating widget)
    pub fn set_current_resolved(&mut self, resolved: ResolvedOutput<O>) {
        self.current_resolved = Some(resolved);
    }

    /// Helper to get target logical resolution without modifying state
    pub fn target_logical_size(&self, target_config_name: Option<&str>) -> (u32, u32) {
        self.resolve(target_config_name).logical_size()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetectedDisplay {
    pub name: String,
    pub make: Option<String>,
    pub model: Option<String>,
    pub position: Option<(i32, i32)>,
    pub is_enabled: bool,
    pub is_primary: bool,
}

impl DetectedDisplay {
    /// Friendly label for UI display, e.g. "DP-2 (LG Electronics LG ULTRAGEAR)"
    pub fn label(&self) -> String {
        let desc = match (&self.make, &self.model) {
            (Some(make), Some(model)) => format!(" ({} {})", make, model),
            (Some(make), None) => format!(" ({})", make),
            (None, Some(model)) => format!(" ({})", model),
            (None, None) => String::new(),
        };
        format!("{}{}", self.name, desc)
    }
}

/// Strip ANSI escape sequences (colors, bold codes) from a string
pub fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut in_escape = false;
    let mut chars = s.chars().peekable();

    while let Some(c) = chars.next() {
        if c == '\x1b' {
            in_escape = true;
            if chars.peek() == Some(&'[') {
                chars.next();
            }
            continue;
        }
        if in_escape {
            // ANSI escape sequence final characters are in the range 0x40 ('@') to 0x7E ('~')
            if (0x40..=0x7E).contains(&(c as u32)) {
                in_escape = false;
            }
            continue;
        }
        out.push(c);
    }
    out
}

/// Clean a display name string (removes ANSI escapes, trims whitespace)
pub fn clean_display_name(s: &str) -> String {
    strip_ansi(s).trim().to_string()
}

/// Sort detected displays deterministically:
/// enabled first -> explicit primary -> origin (0, 0) -> connector name ascending.
pub fn sort_displays(displays: &mut [DetectedDisplay]) {
    displays.sort_by(|a, b| {
        b.is_enabled
            .cmp(&a.is_enabled)
            .then_with(|| b.is_primary.cmp(&a.is_primary))
            .then_with(|| (b.position == Some((0, 0))).cmp(&(a.position == Some((0, 0)))))
            .then_with(|| a.name.cmp(&b.name))
    });
}

/// Find the authoritative primary output name from detected displays:
/// 1. Enabled display marked `is_primary` (`Xwayland primary: true`).
/// 2. Enabled display positioned at compositor origin `(0, 0)`.
pub fn find_primary_output_name(displays: &[DetectedDisplay]) -> Option<String> {
    displays
        .iter()
        .find(|d| d.is_enabled && d.is_primary)
        .or_else(|| {
            displays
                .iter()
                .find(|d| d.is_enabled && d.position == Some((0, 0)))
        })
        .map(|d| d.name.clone())
}

/// Detect connected displays using `cosmic-randr list`
pub fn detect_displays() -> Vec<DetectedDisplay> {
    let output = match Command::new("cosmic-randr").arg("list").output() {
        Ok(out) => out,
        Err(err) => {
            warn!("Failed to run cosmic-randr list: {}", err);
            return Vec::new();
        }
    };

    if !output.status.success() {
        warn!(
            "cosmic-randr list exited with error: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        return Vec::new();
    }

    let text = String::from_utf8_lossy(&output.stdout);
    let mut displays = parse_cosmic_randr_list(&text);
    sort_displays(&mut displays);
    displays
}

/// Query the authoritative primary output connector name from cosmic-randr, if available.
pub fn detect_primary_output_name() -> Option<String> {
    let displays = detect_displays();
    find_primary_output_name(&displays)
}

/// Detect primary or active screen resolution, defaulting to (2560, 1440) WQHD
pub fn detect_primary_resolution() -> (u32, u32) {
    let output = match Command::new("cosmic-randr").arg("list").output() {
        Ok(out) => out,
        Err(_) => return (2560, 1440),
    };
    if !output.status.success() {
        return (2560, 1440);
    }
    let text = String::from_utf8_lossy(&output.stdout);
    parse_resolution_from_cosmic_randr(&text).unwrap_or((2560, 1440))
}

/// Parse current display resolution from `cosmic-randr list` output
pub fn parse_resolution_from_cosmic_randr(text: &str) -> Option<(u32, u32)> {
    let clean = strip_ansi(text);
    for line in clean.lines() {
        if line.contains("(current)") {
            let trimmed = line.trim();
            if let Some(res_str) = trimmed.split_whitespace().next() {
                let mut parts = res_str.split('x');
                if let (Some(w), Some(h)) = (parts.next(), parts.next())
                    && let (Ok(w_val), Ok(h_val)) = (w.parse::<u32>(), h.parse::<u32>())
                {
                    return Some((w_val, h_val));
                }
            }
        }
    }
    None
}

/// Parse output of `cosmic-randr list`
pub fn parse_cosmic_randr_list(text: &str) -> Vec<DetectedDisplay> {
    let clean = strip_ansi(text);
    let mut displays = Vec::new();
    let mut current_display: Option<DetectedDisplay> = None;

    for line in clean.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }

        // Top-level display header starts without indentation, e.g.:
        // "DP-1 (enabled)" or "HDMI-A-1 (disabled)"
        if !line.starts_with(' ') && !line.starts_with('\t') {
            if let Some(disp) = current_display.take() {
                displays.push(disp);
            }

            let is_enabled = trimmed.contains("(enabled)");
            let name = trimmed
                .split_whitespace()
                .next()
                .unwrap_or("")
                .trim()
                .to_string();

            if !name.is_empty() {
                current_display = Some(DetectedDisplay {
                    name,
                    make: None,
                    model: None,
                    position: None,
                    is_enabled,
                    is_primary: false,
                });
            }
        } else if let Some(ref mut disp) = current_display {
            if let Some(stripped) = trimmed.strip_prefix("Make:") {
                disp.make = Some(stripped.trim().to_string());
            } else if let Some(stripped) = trimmed.strip_prefix("Model:") {
                disp.model = Some(stripped.trim().to_string());
            } else if let Some(stripped) = trimmed.strip_prefix("Position:") {
                let mut parts = stripped.trim().split(',');
                if let (Some(x_str), Some(y_str)) = (parts.next(), parts.next())
                    && let (Ok(x), Ok(y)) =
                        (x_str.trim().parse::<i32>(), y_str.trim().parse::<i32>())
                {
                    disp.position = Some((x, y));
                }
            } else if trimmed.starts_with("Xwayland primary: true") {
                disp.is_primary = true;
            }
        }
    }

    if let Some(disp) = current_display {
        displays.push(disp);
    }

    displays
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_strip_ansi() {
        assert_eq!(strip_ansi("\u{1b}[1mDP-1\u{1b}[0m"), "DP-1");
        assert_eq!(strip_ansi("\u{1b}[1;32m(enabled)\u{1b}[0m"), "(enabled)");
        assert_eq!(strip_ansi("Normal text"), "Normal text");
    }

    #[test]
    fn test_clean_display_name() {
        assert_eq!(clean_display_name("  \u{1b}[1mDP-2\u{1b}[0m  "), "DP-2");
        assert_eq!(clean_display_name("DP-1"), "DP-1");
    }

    #[test]
    fn test_parse_cosmic_randr_list_with_ansi() {
        let sample_with_ansi = "\u{1b}[1mDP-2\u{1b}[0m \u{1b}[1;32m(enabled)\u{1b}[0m\u{1b}[1;33m
  Make: \u{1b}[0mLG Electronics\u{1b}[1;33m
  Model: \u{1b}[0mLG ULTRAGEAR\u{1b}[1;33m
  Position: \u{1b}[0m2560,0\u{1b}[1;33m
  Xwayland primary: \u{1b}[0m\u{1b}[31mfalse\u{1b}[0m\u{1b}[1;33m
\u{1b}[1mDP-1\u{1b}[0m \u{1b}[1;32m(enabled)\u{1b}[0m\u{1b}[1;33m
  Make: \u{1b}[0mLG Electronics\u{1b}[1;33m
  Model: \u{1b}[0mLG ULTRAGEAR\u{1b}[1;33m
  Position: \u{1b}[0m0,0\u{1b}[1;33m
  Xwayland primary: \u{1b}[0m\u{1b}[32mtrue\u{1b}[0m\u{1b}[1;33m
";

        let list = parse_cosmic_randr_list(sample_with_ansi);
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].name, "DP-2");
        assert_eq!(list[0].make.as_deref(), Some("LG Electronics"));
        assert_eq!(list[0].model.as_deref(), Some("LG ULTRAGEAR"));
        assert_eq!(list[0].position, Some((2560, 0)));
        assert!(list[0].is_enabled);
        assert!(!list[0].is_primary);

        assert_eq!(list[1].name, "DP-1");
        assert_eq!(list[1].position, Some((0, 0)));
        assert!(list[1].is_enabled);
        assert!(list[1].is_primary);
    }

    #[test]
    fn test_parse_resolution_from_cosmic_randr() {
        let sample = "DP-1 (enabled)
  Modes:
    2560x1440 @ 119.998 Hz (current) (preferred)
    1920x1080 @ 60.000 Hz
";
        let res = parse_resolution_from_cosmic_randr(sample);
        assert_eq!(res, Some((2560, 1440)));
    }

    #[test]
    fn test_output_manager_initial_state_fallback() {
        let mut mgr = OutputManager::<u32>::new((1920, 1080));
        assert_eq!(mgr.fallback_resolution(), (1920, 1080));
        assert!(mgr.outputs().is_empty());

        // Without connected displays, resolves to Active with fallback size and no output handle
        let (resolved, changed) = mgr.update_target(Some("DP-2"));
        assert!(changed);
        assert_eq!(
            resolved,
            ResolvedOutput::Active {
                output: None,
                logical_size: (1920, 1080)
            }
        );
        assert_eq!(resolved.logical_size(), (1920, 1080));
        assert_eq!(resolved.output_name(), None);
        assert_eq!(resolved.bound_output(), None);
    }

    #[test]
    fn test_output_manager_target_specific_and_geometry() {
        let mut mgr = OutputManager::<u32>::new((1920, 1080));

        // Connect DP-1 (ID 1)
        mgr.handle_created(1, Some("DP-1".to_string()));
        mgr.handle_info_update(
            &1,
            Some("DP-1".to_string()),
            Some((2560, 1440)),
            Some((0, 0)),
            Some(1.0),
        );

        // Target is DP-1
        let (resolved, changed) = mgr.update_target(Some("DP-1"));
        assert!(changed);
        assert_eq!(
            resolved,
            ResolvedOutput::Specific {
                name: "DP-1".to_string(),
                output: 1,
                logical_size: (2560, 1440),
            }
        );
        assert_eq!(resolved.logical_size(), (2560, 1440));
        assert_eq!(resolved.output_name(), Some("DP-1"));
        assert_eq!(resolved.specific_output(), Some(&1));

        // Calling update_target again without changes should return changed = false
        let (_, changed_again) = mgr.update_target(Some("DP-1"));
        assert!(!changed_again);
    }

    #[test]
    fn test_output_manager_multimonitor_isolation() {
        let mut mgr = OutputManager::<u32>::new((1920, 1080));

        // Monitor A: DP-1 = 1920x1080
        mgr.handle_created(1, Some("DP-1".to_string()));
        mgr.handle_info_update(
            &1,
            Some("DP-1".to_string()),
            Some((1920, 1080)),
            Some((0, 0)),
            Some(1.0),
        );

        // Monitor B: DP-2 = 3840x2160
        mgr.handle_created(2, Some("DP-2".to_string()));
        mgr.handle_info_update(
            &2,
            Some("DP-2".to_string()),
            Some((3840, 2160)),
            Some((1920, 0)),
            Some(1.0),
        );

        // Target A gets exactly 1920x1080
        let res_a = mgr.resolve(Some("DP-1"));
        assert_eq!(res_a.logical_size(), (1920, 1080));

        // Target B gets exactly 3840x2160
        let res_b = mgr.resolve(Some("DP-2"));
        assert_eq!(res_b.logical_size(), (3840, 2160));

        // Updating target A does not pollute target B
        assert_eq!(mgr.target_logical_size(Some("DP-1")), (1920, 1080));
        assert_eq!(mgr.target_logical_size(Some("DP-2")), (3840, 2160));
    }

    #[test]
    fn test_output_manager_hotplug_attach_and_disconnect() {
        let mut mgr = OutputManager::<u32>::new((1280, 720));

        // User configured target "DP-2", but only DP-1 is connected initially
        mgr.handle_created(1, Some("DP-1".to_string()));
        mgr.handle_info_update(
            &1,
            Some("DP-1".to_string()),
            Some((1920, 1080)),
            Some((0, 0)),
            Some(1.0),
        );

        let (init_resolved, _) = mgr.update_target(Some("DP-2"));
        // Falls back to Active bound to DP-1 because DP-2 is not yet connected
        assert_eq!(
            init_resolved,
            ResolvedOutput::Active {
                output: Some(1),
                logical_size: (1920, 1080)
            }
        );

        // Now DP-2 is hot-plugged!
        mgr.handle_created(2, Some("DP-2".to_string()));
        mgr.handle_info_update(
            &2,
            Some("DP-2".to_string()),
            Some((2560, 1440)),
            Some((1920, 0)),
            Some(1.0),
        );

        // update_target must detect transition from Active -> Specific
        let (plugged_resolved, changed) = mgr.update_target(Some("DP-2"));
        assert!(changed, "Must detect that DP-2 became available!");
        assert_eq!(
            plugged_resolved,
            ResolvedOutput::Specific {
                name: "DP-2".to_string(),
                output: 2,
                logical_size: (2560, 1440),
            }
        );

        // Now DP-2 is unplugged!
        mgr.handle_removed(&2);

        // update_target must detect transition from Specific -> Active
        let (unplugged_resolved, changed) = mgr.update_target(Some("DP-2"));
        assert!(changed, "Must detect that DP-2 was removed and fall back!");
        assert_eq!(
            unplugged_resolved,
            ResolvedOutput::Active {
                output: Some(1),
                logical_size: (1920, 1080)
            }
        );

        // Now DP-2 is re-connected!
        mgr.handle_created(3, Some("DP-2".to_string()));
        mgr.handle_info_update(
            &3,
            Some("DP-2".to_string()),
            Some((2560, 1440)),
            Some((1920, 0)),
            Some(1.0),
        );

        // update_target must detect re-connection!
        let (reconnected_resolved, changed) = mgr.update_target(Some("DP-2"));
        assert!(changed, "Must detect that DP-2 reconnected!");
        assert_eq!(
            reconnected_resolved,
            ResolvedOutput::Specific {
                name: "DP-2".to_string(),
                output: 3,
                logical_size: (2560, 1440),
            }
        );
    }

    #[test]
    fn test_output_manager_active_fallback_with_differing_resolutions() {
        let mut mgr = OutputManager::<u32>::new((1280, 720));

        // DP-1 = 1920x1080 (output id: 1)
        mgr.handle_created(1, Some("DP-1".to_string()));
        mgr.handle_info_update(
            &1,
            Some("DP-1".to_string()),
            Some((1920, 1080)),
            Some((0, 0)),
            Some(1.0),
        );

        // DP-2 = 3840x2160 (output id: 2)
        mgr.handle_created(2, Some("DP-2".to_string()));
        mgr.handle_info_update(
            &2,
            Some("DP-2".to_string()),
            Some((3840, 2160)),
            Some((1920, 0)),
            Some(1.0),
        );

        // When active output is set to DP-2 (id: 2)
        mgr.set_active_output(Some(2));

        // Active fallback should resolve geometry and output handle matching DP-2 (3840x2160)
        let resolved = mgr.resolve(None);
        assert_eq!(
            resolved,
            ResolvedOutput::Active {
                output: Some(2),
                logical_size: (3840, 2160)
            }
        );
        assert_eq!(resolved.logical_size(), (3840, 2160));
        assert_eq!(resolved.bound_output(), Some(&2));

        // And if active output is set to DP-1 (id: 1)
        mgr.set_active_output(Some(1));
        let resolved_1 = mgr.resolve(None);
        assert_eq!(
            resolved_1,
            ResolvedOutput::Active {
                output: Some(1),
                logical_size: (1920, 1080)
            }
        );
        assert_eq!(resolved_1.logical_size(), (1920, 1080));
        assert_eq!(resolved_1.bound_output(), Some(&1));
    }

    #[test]
    fn test_runtime_event_sequence_active_output_detection_via_primary_name() {
        let mut mgr = OutputManager::<u32>::new((1280, 720));

        // Created DP-1
        mgr.handle_created(1, Some("DP-1".to_string()));
        // InfoUpdate DP-1 = 1920x1080 at (1920, 0)
        mgr.handle_info_update(
            &1,
            Some("DP-1".to_string()),
            Some((1920, 1080)),
            Some((1920, 0)),
            Some(1.0),
        );

        // Created DP-2
        mgr.handle_created(2, Some("DP-2".to_string()));
        // InfoUpdate DP-2 = 3840x2160 at (0, 0)
        mgr.handle_info_update(
            &2,
            Some("DP-2".to_string()),
            Some((3840, 2160)),
            Some((0, 0)),
            Some(1.0),
        );

        // Runtime detection path: cosmic-randr designates DP-2 as primary
        let active = mgr.determine_active_output(Some("DP-2"));
        assert_eq!(active, Some(2));
        mgr.set_active_output(active);

        // resolve(None) -> 3840x2160
        let (resolved, changed) = mgr.update_target(None);
        assert_eq!(resolved.logical_size(), (3840, 2160));
        assert!(changed);
    }

    #[test]
    fn test_runtime_event_sequence_active_output_detection_via_origin_position() {
        let mut mgr = OutputManager::<u32>::new((1280, 720));

        // Created DP-1: 1920x1080 at (1920, 0)
        mgr.handle_created(1, Some("DP-1".to_string()));
        mgr.handle_info_update(
            &1,
            Some("DP-1".to_string()),
            Some((1920, 1080)),
            Some((1920, 0)),
            Some(1.0),
        );

        // Created DP-2: 3840x2160 at (0, 0) (Wayland global compositor origin)
        mgr.handle_created(2, Some("DP-2".to_string()));
        mgr.handle_info_update(
            &2,
            Some("DP-2".to_string()),
            Some((3840, 2160)),
            Some((0, 0)),
            Some(1.0),
        );

        // Runtime detection path: no cosmic-randr primary name, falls back to Wayland origin (0, 0)
        let active = mgr.determine_active_output(None);
        assert_eq!(
            active,
            Some(2),
            "Output located at global (0, 0) must be designated active"
        );
        mgr.set_active_output(active);

        // resolve(None) -> 3840x2160
        let resolved = mgr.resolve(None);
        assert_eq!(resolved.logical_size(), (3840, 2160));
    }

    #[test]
    fn test_active_output_change_detected_for_identical_resolutions() {
        let mut mgr = OutputManager::<u32>::new((2560, 1440));

        // Both monitors are 2560x1440; DP-2 arrives first, then DP-1 (primary at 0,0)
        mgr.handle_info_update(
            &2,
            Some("DP-2".to_string()),
            Some((2560, 1440)),
            Some((2560, 0)),
            Some(1.0),
        );
        mgr.update_active_output(Some("DP-1"));
        let (first_resolved, changed_first) = mgr.update_target(None);
        assert!(changed_first);
        assert_eq!(first_resolved.bound_output(), Some(&2));

        // Now DP-1 arrives
        mgr.handle_info_update(
            &1,
            Some("DP-1".to_string()),
            Some((2560, 1440)),
            Some((0, 0)),
            Some(1.0),
        );
        mgr.update_active_output(Some("DP-1"));
        let (second_resolved, changed_second) = mgr.update_target(None);
        assert!(
            changed_second,
            "Switching active output between identical-resolution monitors must report changed=true"
        );
        assert_eq!(second_resolved.bound_output(), Some(&1));
    }

    #[test]
    fn test_is_preferred_output_ready() {
        let mut mgr = OutputManager::<u32>::new((2560, 1440));

        // Only DP-2 (secondary) connected so far
        mgr.handle_info_update(
            &2,
            Some("DP-2".to_string()),
            Some((2560, 1440)),
            Some((2560, 0)),
            Some(1.0),
        );

        // Configured for DP-1: not ready yet
        assert!(!mgr.is_preferred_output_ready(Some("DP-1"), Some("DP-1")));
        // Configured for Default with primary_name = DP-1: not ready yet
        assert!(!mgr.is_preferred_output_ready(None, Some("DP-1")));
        // Configured for Default with no primary_name: waits for (0, 0)
        assert!(!mgr.is_preferred_output_ready(None, None));

        // Now DP-1 arrives at (0, 0)
        mgr.handle_info_update(
            &1,
            Some("DP-1".to_string()),
            Some((2560, 1440)),
            Some((0, 0)),
            Some(1.0),
        );

        assert!(mgr.is_preferred_output_ready(Some("DP-1"), Some("DP-1")));
        assert!(mgr.is_preferred_output_ready(None, Some("DP-1")));
        assert!(mgr.is_preferred_output_ready(None, None));
    }

    #[test]
    fn test_sort_displays_and_find_primary_fallback() {
        let mut displays = vec![
            DetectedDisplay {
                name: "HDMI-A-1".to_string(),
                make: None,
                model: None,
                position: Some((0, 0)),
                is_enabled: false,
                is_primary: false,
            },
            DetectedDisplay {
                name: "DP-2".to_string(),
                make: None,
                model: None,
                position: Some((2560, 0)),
                is_enabled: true,
                is_primary: false,
            },
            DetectedDisplay {
                name: "DP-1".to_string(),
                make: None,
                model: None,
                position: Some((0, 0)),
                is_enabled: true,
                is_primary: false,
            },
        ];

        sort_displays(&mut displays);
        assert_eq!(displays[0].name, "DP-1");
        assert_eq!(displays[1].name, "DP-2");
        assert_eq!(displays[2].name, "HDMI-A-1");

        // Without Xwayland primary flag, find_primary_output_name falls back to enabled (0, 0)
        assert_eq!(find_primary_output_name(&displays).as_deref(), Some("DP-1"));

        // Explicit Xwayland primary overrides (0, 0)
        displays[1].is_primary = true;
        sort_displays(&mut displays);
        assert_eq!(displays[0].name, "DP-2");
        assert_eq!(find_primary_output_name(&displays).as_deref(), Some("DP-2"));
    }
}
