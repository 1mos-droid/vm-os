//! Multi-monitor DRM/KMS display layout planning and hotplug reconciliation.
//!
//! Kept free of DRM/udev FFI handles so it is always compiled and unit-tested
//! across both `winit` and bare-metal `kms` builds.

use std::collections::HashSet;

/// Upper bound on combined software framebuffer width (8K UHD).
pub const MAX_CANVAS_WIDTH: u32 = 7680;
/// Upper bound on combined software framebuffer height (8K UHD).
pub const MAX_CANVAS_HEIGHT: u32 = 4320;

/// Multi-monitor topology requested for the desktop canvas.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DisplayArrangement {
    /// Side-by-side horizontal extended desktop (default).
    #[default]
    Extend,
    /// Overlapping mirrored viewports anchored at `(0, 0)`.
    Mirror,
}

impl DisplayArrangement {
    /// Read layout arrangement from `HYPEROS_DISPLAY_LAYOUT` (`mirror`/`clone` vs `extend`).
    pub fn from_env() -> Self {
        match std::env::var("HYPEROS_DISPLAY_LAYOUT")
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase()
            .as_str()
        {
            "mirror" | "clone" => Self::Mirror,
            _ => Self::Extend,
        }
    }
}

/// Hardware connector summary discovered from DRM/KMS enumeration.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConnectorDescriptor {
    pub id: u32,
    pub name: String,
    pub width: u32,
    pub height: u32,
    pub preferred: bool,
}

/// Positioned output viewport inside the unified software framebuffer canvas.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlannedOutput {
    pub id: u32,
    pub name: String,
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

/// Complete multi-monitor layout plan and combined canvas bounds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DisplayLayoutPlan {
    pub canvas_width: u32,
    pub canvas_height: u32,
    pub outputs: Vec<PlannedOutput>,
}

/// Difference between two display layout plans after a DRM/udev hotplug event.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HotplugDiff {
    pub added: Vec<String>,
    pub removed: Vec<String>,
    pub canvas_changed: bool,
    pub topology_changed: bool,
}

/// Compute a deterministic multi-monitor canvas plan from connected DRM outputs.
///
/// Honors `primary_hint` (from `HYPEROS_DRM_OUTPUT`) as the leftmost primary output,
/// then orders remaining outputs with preferred modes first while preserving stable
/// enumeration order. Extended layouts stop adding extra outputs if they would
/// exceed [`MAX_CANVAS_WIDTH`].
pub fn plan_display_layout(
    connectors: &[ConnectorDescriptor],
    primary_hint: Option<&str>,
    arrangement: DisplayArrangement,
) -> Result<DisplayLayoutPlan, String> {
    let mut indexed: Vec<(usize, &ConnectorDescriptor)> = connectors
        .iter()
        .enumerate()
        .filter(|(_, c)| c.width > 0 && c.height > 0)
        .collect();

    if indexed.is_empty() {
        return Err("no connected DRM outputs with non-zero dimensions".to_string());
    }

    let hint = primary_hint.map(str::trim).filter(|s| !s.is_empty());
    indexed.sort_by_key(|(idx, c)| {
        let is_primary = hint.is_some_and(|h| c.name == h);
        (!is_primary, !c.preferred, *idx)
    });

    let mut outputs = Vec::with_capacity(indexed.len());
    let mut canvas_width: u32 = 0;
    let mut canvas_height: u32 = 0;

    match arrangement {
        DisplayArrangement::Extend => {
            let mut cursor_x: u32 = 0;
            for (_, conn) in indexed {
                let w = conn.width.min(MAX_CANVAS_WIDTH);
                let h = conn.height.min(MAX_CANVAS_HEIGHT);
                if !outputs.is_empty() && cursor_x.saturating_add(w) > MAX_CANVAS_WIDTH {
                    continue;
                }
                outputs.push(PlannedOutput {
                    id: conn.id,
                    name: conn.name.clone(),
                    x: cursor_x,
                    y: 0,
                    width: w,
                    height: h,
                });
                cursor_x = cursor_x.saturating_add(w);
                canvas_width = canvas_width.max(cursor_x);
                canvas_height = canvas_height.max(h);
            }
        }
        DisplayArrangement::Mirror => {
            for (_, conn) in indexed {
                let w = conn.width.min(MAX_CANVAS_WIDTH);
                let h = conn.height.min(MAX_CANVAS_HEIGHT);
                outputs.push(PlannedOutput {
                    id: conn.id,
                    name: conn.name.clone(),
                    x: 0,
                    y: 0,
                    width: w,
                    height: h,
                });
                canvas_width = canvas_width.max(w);
                canvas_height = canvas_height.max(h);
            }
        }
    }

    Ok(DisplayLayoutPlan {
        canvas_width,
        canvas_height,
        outputs,
    })
}

/// Compare an existing display layout plan against a freshly probed one.
pub fn reconcile_layout(prev: &DisplayLayoutPlan, next: &DisplayLayoutPlan) -> HotplugDiff {
    let prev_names: HashSet<&str> = prev.outputs.iter().map(|o| o.name.as_str()).collect();
    let next_names: HashSet<&str> = next.outputs.iter().map(|o| o.name.as_str()).collect();

    let added: Vec<String> = next
        .outputs
        .iter()
        .filter(|o| !prev_names.contains(o.name.as_str()))
        .map(|o| o.name.clone())
        .collect();
    let removed: Vec<String> = prev
        .outputs
        .iter()
        .filter(|o| !next_names.contains(o.name.as_str()))
        .map(|o| o.name.clone())
        .collect();

    let canvas_changed =
        prev.canvas_width != next.canvas_width || prev.canvas_height != next.canvas_height;
    let topology_changed = canvas_changed || prev.outputs != next.outputs;

    HotplugDiff {
        added,
        removed,
        canvas_changed,
        topology_changed,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn conn(id: u32, name: &str, w: u32, h: u32, preferred: bool) -> ConnectorDescriptor {
        ConnectorDescriptor {
            id,
            name: name.to_string(),
            width: w,
            height: h,
            preferred,
        }
    }

    #[test]
    fn extend_layout_places_monitors_horizontally_and_respects_primary_hint() {
        let conns = vec![
            conn(1, "HDMI-A-1", 1920, 1080, true),
            conn(2, "DP-1", 2560, 1440, true),
        ];

        let plan = plan_display_layout(&conns, Some("DP-1"), DisplayArrangement::Extend).unwrap();
        assert_eq!(plan.canvas_width, 4480);
        assert_eq!(plan.canvas_height, 1440);
        assert_eq!(plan.outputs.len(), 2);
        assert_eq!(plan.outputs[0].name, "DP-1");
        assert_eq!((plan.outputs[0].x, plan.outputs[0].y), (0, 0));
        assert_eq!(plan.outputs[1].name, "HDMI-A-1");
        assert_eq!((plan.outputs[1].x, plan.outputs[1].y), (2560, 0));
    }

    #[test]
    fn mirror_layout_anchors_all_outputs_at_origin() {
        let conns = vec![
            conn(1, "eDP-1", 1920, 1080, true),
            conn(2, "HDMI-A-1", 1280, 720, true),
        ];

        let plan = plan_display_layout(&conns, None, DisplayArrangement::Mirror).unwrap();
        assert_eq!(plan.canvas_width, 1920);
        assert_eq!(plan.canvas_height, 1080);
        assert_eq!(plan.outputs[0].x, 0);
        assert_eq!(plan.outputs[1].x, 0);
    }

    #[test]
    fn extend_layout_clamps_to_max_canvas_bounds_and_rejects_empty() {
        assert!(plan_display_layout(&[], None, DisplayArrangement::Extend).is_err());
        assert!(plan_display_layout(
            &[conn(1, "VGA-1", 0, 0, false)],
            None,
            DisplayArrangement::Extend
        )
        .is_err());

        let conns = vec![
            conn(1, "DP-1", 3840, 2160, true),
            conn(2, "DP-2", 3840, 2160, true),
            conn(3, "DP-3", 1920, 1080, true),
        ];
        let plan = plan_display_layout(&conns, None, DisplayArrangement::Extend).unwrap();
        assert_eq!(plan.outputs.len(), 2);
        assert_eq!(plan.canvas_width, MAX_CANVAS_WIDTH);
        assert_eq!(plan.canvas_height, 2160);
    }

    #[test]
    fn reconcile_layout_detects_hotplug_add_remove_and_steady_state() {
        let single = plan_display_layout(
            &[conn(1, "eDP-1", 1920, 1080, true)],
            None,
            DisplayArrangement::Extend,
        )
        .unwrap();
        let dual = plan_display_layout(
            &[
                conn(1, "eDP-1", 1920, 1080, true),
                conn(2, "DP-1", 2560, 1440, true),
            ],
            None,
            DisplayArrangement::Extend,
        )
        .unwrap();

        let added_diff = reconcile_layout(&single, &dual);
        assert_eq!(added_diff.added, vec!["DP-1"]);
        assert!(added_diff.removed.is_empty());
        assert!(added_diff.canvas_changed);
        assert!(added_diff.topology_changed);

        let removed_diff = reconcile_layout(&dual, &single);
        assert!(removed_diff.added.is_empty());
        assert_eq!(removed_diff.removed, vec!["DP-1"]);
        assert!(removed_diff.canvas_changed);
        assert!(removed_diff.topology_changed);

        let steady = reconcile_layout(&dual, &dual);
        assert!(steady.added.is_empty());
        assert!(steady.removed.is_empty());
        assert!(!steady.canvas_changed);
        assert!(!steady.topology_changed);
    }
}
