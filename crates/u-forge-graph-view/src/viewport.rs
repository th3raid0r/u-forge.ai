use glam::Vec2;

/// Canvas level of detail selected by zoom.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LodLevel {
    Dot,
    Label,
    Full,
}

/// Camera/viewport state for culling and LOD decisions.
#[derive(Debug, Clone)]
pub struct Viewport {
    center: Vec2,
    size: Vec2,
    zoom: f32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ViewportError {
    NonFiniteCenter,
    NonFiniteSize,
    InvalidZoom,
}

impl std::fmt::Display for ViewportError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NonFiniteCenter => f.write_str("viewport center must be finite"),
            Self::NonFiniteSize => f.write_str("viewport size must be finite"),
            Self::InvalidZoom => f.write_str("viewport zoom must be finite and positive"),
        }
    }
}

impl std::error::Error for ViewportError {}

impl Viewport {
    pub fn new(center: Vec2, size: Vec2, zoom: f32) -> Result<Self, ViewportError> {
        if !center.is_finite() {
            return Err(ViewportError::NonFiniteCenter);
        }
        if !size.is_finite() {
            return Err(ViewportError::NonFiniteSize);
        }
        if !zoom.is_finite() || zoom <= 0.0 {
            return Err(ViewportError::InvalidZoom);
        }
        Ok(Self { center, size, zoom })
    }

    pub fn center(&self) -> Vec2 {
        self.center
    }

    pub fn size(&self) -> Vec2 {
        self.size
    }

    pub fn zoom(&self) -> f32 {
        self.zoom
    }

    pub fn set_center(&mut self, center: Vec2) -> Result<(), ViewportError> {
        if !center.is_finite() {
            return Err(ViewportError::NonFiniteCenter);
        }
        self.center = center;
        Ok(())
    }

    pub fn set_size(&mut self, size: Vec2) -> Result<(), ViewportError> {
        if !size.is_finite() {
            return Err(ViewportError::NonFiniteSize);
        }
        self.size = size;
        Ok(())
    }

    pub fn set_zoom(&mut self, zoom: f32) -> Result<(), ViewportError> {
        if !zoom.is_finite() || zoom <= 0.0 {
            return Err(ViewportError::InvalidZoom);
        }
        self.zoom = zoom;
        Ok(())
    }
}

/// Zoom thresholds for LOD transitions.
const LOD_DOT_THRESHOLD: f32 = 0.25;
const LOD_LABEL_THRESHOLD: f32 = 0.6;

impl Viewport {
    /// Construct a camera that contains every point with screen-space padding.
    pub fn fit_points(points: &[Vec2], size: Vec2, padding: f32) -> Result<Self, ViewportError> {
        if points.is_empty() {
            return Self::new(Vec2::ZERO, size, 1.0);
        }
        let mut min = points[0];
        let mut max = points[0];
        for point in &points[1..] {
            min = min.min(*point);
            max = max.max(*point);
        }
        let extent = (max - min).max(Vec2::splat(1.0));
        let available = (size - Vec2::splat(padding.max(0.0) * 2.0)).max(Vec2::splat(1.0));
        let zoom = (available.x / extent.x)
            .min(available.y / extent.y)
            .clamp(0.05, 8.0);
        Self::new((min + max) * 0.5, size, zoom)
    }

    /// World-space bounding rectangle `(min, max)`.
    pub fn world_rect(&self) -> (Vec2, Vec2) {
        let half = self.size / (2.0 * self.zoom);
        (self.center - half, self.center + half)
    }

    /// Current LOD level based on zoom.
    pub fn lod_level(&self) -> LodLevel {
        if self.zoom < LOD_DOT_THRESHOLD {
            LodLevel::Dot
        } else if self.zoom < LOD_LABEL_THRESHOLD {
            LodLevel::Label
        } else {
            LodLevel::Full
        }
    }

    /// Convert a world-space position to screen-space position.
    pub fn world_to_screen(&self, world_pos: Vec2) -> Vec2 {
        (world_pos - self.center) * self.zoom + self.size * 0.5
    }

    /// Convert a screen-space position to world-space position.
    pub fn screen_to_world(&self, screen_pos: Vec2) -> Vec2 {
        (screen_pos - self.size * 0.5) / self.zoom + self.center
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn viewport_transforms_roundtrip() {
        let vp = Viewport::new(Vec2::new(100.0, 200.0), Vec2::new(800.0, 600.0), 1.5).unwrap();
        let world = Vec2::new(150.0, 250.0);
        let screen = vp.world_to_screen(world);
        let back = vp.screen_to_world(screen);
        assert!((world - back).length() < 0.01);
    }

    #[test]
    fn pan_and_pointer_anchored_zoom_use_canvas_local_pixels() {
        let size = Vec2::new(800.0, 600.0);
        let mut vp = Viewport::new(Vec2::new(25.0, -40.0), size, 2.0).unwrap();
        let mouse = Vec2::new(130.0, 215.0);
        let delta = Vec2::new(30.0, -10.0);
        let world = vp.screen_to_world(mouse);
        vp.set_center(vp.center() - delta / vp.zoom()).unwrap();
        assert_eq!(vp.world_to_screen(world), mouse + delta);

        let anchor = vp.screen_to_world(mouse);
        vp.set_zoom(4.0).unwrap();
        let drift = vp.world_to_screen(anchor) - mouse;
        vp.set_center(vp.center() + drift / vp.zoom()).unwrap();
        assert_eq!(vp.screen_to_world(mouse), anchor);
    }

    #[test]
    fn lod_levels_match_zoom() {
        let make = |zoom| Viewport::new(Vec2::ZERO, Vec2::new(800.0, 600.0), zoom).unwrap();
        assert_eq!(make(0.1).lod_level(), LodLevel::Dot);
        assert_eq!(make(0.25).lod_level(), LodLevel::Label);
        assert_eq!(make(0.4).lod_level(), LodLevel::Label);
        assert_eq!(make(0.6).lod_level(), LodLevel::Full);
        assert_eq!(make(1.0).lod_level(), LodLevel::Full);
    }

    #[test]
    fn fit_points_centers_and_contains_graph() {
        let points = [Vec2::new(-100.0, -50.0), Vec2::new(100.0, 50.0)];
        let viewport = Viewport::fit_points(&points, Vec2::new(800.0, 600.0), 40.0).unwrap();
        assert_eq!(viewport.center(), Vec2::ZERO);
        let (min, max) = viewport.world_rect();
        assert!(points.iter().all(|point| point.x >= min.x
            && point.x <= max.x
            && point.y >= min.y
            && point.y <= max.y));
    }

    #[test]
    fn viewport_rejects_non_finite_or_non_positive_state() {
        let size = Vec2::new(800.0, 600.0);
        assert!(matches!(
            Viewport::new(Vec2::new(f32::NAN, 0.0), size, 1.0),
            Err(ViewportError::NonFiniteCenter)
        ));
        assert!(matches!(
            Viewport::new(Vec2::ZERO, Vec2::new(f32::INFINITY, 1.0), 1.0),
            Err(ViewportError::NonFiniteSize)
        ));
        assert!(matches!(
            Viewport::new(Vec2::ZERO, size, 0.0),
            Err(ViewportError::InvalidZoom)
        ));
        assert!(matches!(
            Viewport::new(Vec2::ZERO, size, f32::NAN),
            Err(ViewportError::InvalidZoom)
        ));
    }
}
