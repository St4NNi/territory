use futures_util::{SinkExt, StreamExt};
use geo::{
    Area, BooleanOps, BoundingRect, Centroid, Contains, Coord, Intersects, Line, LineString,
    Polygon as GeoPolygon, coord,
};
use rand::Rng;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::{RwLock, mpsc};
use tokio_tungstenite::{accept_async, tungstenite::Message};

// World configuration
const WORLD_RADIUS: f32 = 6000.0;
const WORLD_AREA: f32 = std::f32::consts::PI * WORLD_RADIUS * WORLD_RADIUS;

// Player configuration
const PLAYER_SPEED: f32 = 5.0;
const PLAYER_BOOST_MULTIPLIER: f32 = 1.5;
const BOOST_TERRITORY_DRAIN_PER_SECOND: f32 = 0.01;
const FRAMES_PER_SECOND: f32 = 60.0;
const BOOST_TERRITORY_DRAIN: f32 = BOOST_TERRITORY_DRAIN_PER_SECOND / FRAMES_PER_SECOND;
const PLAYER_SIZE: f32 = 20.0;
const MAX_TURN_SPEED: f32 = 0.15;

// Collision configuration
const TRAIL_COLLISION_DISTANCE: f32 = 12.0;
const WALL_COLLISION_DISTANCE: f32 = 6.0;
const MIN_TRAIL_LENGTH_FOR_COLLISION: usize = 15;

// Wall configuration
const WALL_PIXELS_PER_PERCENT: f32 = 100.0;
const INITIAL_WALL_BUDGET: f32 = 300.0;

// Territory configuration
const INITIAL_TERRITORY_RADIUS: f32 = 150.0;
const TRAIL_POINT_DISTANCE: f32 = 10.0;
const MIN_TERRITORY_PERCENT: f32 = 0.05;
const WIN_TERRITORY_PERCENT: f32 = 100.0;

// Delta compression configuration
const FULL_STATE_INTERVAL: u32 = 60; // Send full state every 60 frames
const POSITION_THRESHOLD: f32 = 0.5; // Minimum position change to send delta
const ANGLE_THRESHOLD: f32 = 0.01; // Minimum angle change to send delta
const DISTANT_PLAYER_UPDATE_INTERVAL: u32 = 10; // Update distant players less frequently
const DISTANT_PLAYER_THRESHOLD: f32 = 2000.0; // Distance threshold for "distant" players

// ============================================================================
// GEOMETRY HELPER FUNCTIONS - Using geo crate primitives
// ============================================================================

/// Calculate distance between two coordinates
fn coord_distance(a: &Coord<f32>, b: &Coord<f32>) -> f32 {
    let dx = a.x - b.x;
    let dy = a.y - b.y;
    (dx * dx + dy * dy).sqrt()
}

/// Calculate distance from a point to a line segment
fn coord_distance_to_segment(point: &Coord<f32>, p1: &Coord<f32>, p2: &Coord<f32>) -> f32 {
    let dx = p2.x - p1.x;
    let dy = p2.y - p1.y;
    let len_sq = dx * dx + dy * dy;

    if len_sq < 0.001 {
        return coord_distance(point, p1);
    }

    let t = ((point.x - p1.x) * dx + (point.y - p1.y) * dy) / len_sq;
    let t = t.clamp(0.0, 1.0);

    let closest = coord! { x: p1.x + t * dx, y: p1.y + t * dy };
    coord_distance(point, &closest)
}

/// Check if two line segments intersect using geo's Intersects trait
fn segments_intersect(p1: &Coord<f32>, p2: &Coord<f32>, p3: &Coord<f32>, p4: &Coord<f32>) -> bool {
    let line1 = Line::new(*p1, *p2);
    let line2 = Line::new(*p3, *p4);
    line1.intersects(&line2)
}

/// Create a circle as a LineString
fn create_circle_linestring(center: Coord<f32>, radius: f32, segments: usize) -> LineString<f32> {
    let coords: Vec<Coord<f32>> = (0..segments)
        .map(|i| {
            let angle = (i as f32 / segments as f32) * std::f32::consts::TAU;
            coord! { x: center.x + radius * angle.cos(), y: center.y + radius * angle.sin() }
        })
        .collect();
    LineString::new(coords)
}

/// Find the closest point on a polygon's exterior to a given point
fn find_closest_point_on_linestring(
    point: &Coord<f32>,
    linestring: &LineString<f32>,
) -> (usize, Coord<f32>, f32) {
    let coords: Vec<_> = linestring.coords().collect();
    if coords.is_empty() {
        return (0, *point, f32::MAX);
    }

    let mut best_idx = 0;
    let mut best_point = *coords[0];
    let mut best_dist = f32::MAX;

    for i in 0..coords.len() {
        let j = (i + 1) % coords.len();
        let p1 = coords[i];
        let p2 = coords[j];

        // Project point onto segment
        let dx = p2.x - p1.x;
        let dy = p2.y - p1.y;
        let len_sq = dx * dx + dy * dy;

        let t = if len_sq < 0.001 {
            0.0
        } else {
            ((point.x - p1.x) * dx + (point.y - p1.y) * dy) / len_sq
        };
        let t = t.clamp(0.0, 1.0);

        let closest = coord! { x: p1.x + t * dx, y: p1.y + t * dy };
        let dist = coord_distance(point, &closest);

        if dist < best_dist {
            best_dist = dist;
            best_point = closest;
            best_idx = i;
        }
    }

    (best_idx, best_point, best_dist)
}

/// Calculate polygon area using geo's Area trait
fn polygon_area(polygon: &GeoPolygon<f32>) -> f32 {
    polygon.unsigned_area()
}

/// Convert LineString to Vec<Coord>
fn linestring_to_coords(ls: &LineString<f32>) -> Vec<Coord<f32>> {
    ls.coords().copied().collect()
}

/// Convert GeoPolygon exterior to Vec<Coord>
fn polygon_to_coords(poly: &GeoPolygon<f32>) -> Vec<Coord<f32>> {
    poly.exterior().coords().copied().collect()
}

/// Create a GeoPolygon from coordinates
fn coords_to_polygon(coords: &[Coord<f32>]) -> Option<GeoPolygon<f32>> {
    if coords.len() < 3 {
        return None;
    }
    Some(GeoPolygon::new(LineString::new(coords.to_vec()), vec![]))
}

/// Helper to check if LineString is empty
fn linestring_is_empty(ls: &LineString<f32>) -> bool {
    ls.0.is_empty()
}

/// Helper to get LineString length (number of coords)
fn linestring_len(ls: &LineString<f32>) -> usize {
    ls.0.len()
}

/// Helper to get last coord from LineString
fn linestring_last(ls: &LineString<f32>) -> Option<Coord<f32>> {
    ls.0.last().copied()
}

/// Helper to push a coord to LineString
fn linestring_push(ls: &mut LineString<f32>, coord: Coord<f32>) {
    ls.0.push(coord);
}

/// Helper to clear a LineString
fn linestring_clear(ls: &mut LineString<f32>) {
    ls.0.clear();
}

/// Shrink a polygon toward its centroid
fn shrink_polygon(
    polygon: &GeoPolygon<f32>,
    amount: f32,
    anchor: Option<&Coord<f32>>,
) -> GeoPolygon<f32> {
    let coords = polygon_to_coords(polygon);
    if coords.len() < 3 || amount <= 0.0 {
        return polygon.clone();
    }

    let centroid = match polygon.centroid() {
        Some(c) => c,
        None => return polygon.clone(),
    };

    let mut result = Vec::with_capacity(coords.len());

    for c in &coords {
        let dx = c.x - centroid.x();
        let dy = c.y - centroid.y();
        let dist = (dx * dx + dy * dy).sqrt();

        if dist < 0.001 {
            result.push(*c);
            continue;
        }

        let mut shrink = amount;
        if let Some(anchor_pt) = anchor {
            let anchor_dist = ((c.x - anchor_pt.x).powi(2) + (c.y - anchor_pt.y).powi(2)).sqrt();
            let anchor_factor = (anchor_dist / 200.0).min(1.0);
            shrink *= anchor_factor;
        }

        let new_dist = (dist - shrink).max(dist * 0.1);
        let scale = new_dist / dist;

        result.push(coord! { x: centroid.x() + dx * scale, y: centroid.y() + dy * scale });
    }

    let result_poly = match coords_to_polygon(&result) {
        Some(p) => p,
        None => return polygon.clone(),
    };

    if result_poly.unsigned_area() < 100.0 {
        return polygon.clone();
    }

    result_poly
}

/// Find closest point on territory boundary
fn find_closest_point_on_territory(
    point: &Coord<f32>,
    territory: &GeoPolygon<f32>,
) -> (Coord<f32>, f32) {
    let (_, closest, dist) = find_closest_point_on_linestring(point, territory.exterior());
    (closest, dist)
}

/// Merges a trail with a polygon and returns (new_territory, captured_area_polygon)
/// Uses geo's BooleanOps for cleaner polygon operations
fn merge_trail_with_polygon(
    trail: &[Coord<f32>],
    polygon: &GeoPolygon<f32>,
) -> (GeoPolygon<f32>, GeoPolygon<f32>) {
    let poly_coords = polygon_to_coords(polygon);
    if trail.len() < 2 || poly_coords.len() < 3 {
        return (
            polygon.clone(),
            GeoPolygon::new(LineString::new(vec![]), vec![]),
        );
    }

    let trail_start = &trail[0];
    let trail_end = &trail[trail.len() - 1];

    let exterior = polygon.exterior();
    let (start_idx, start_point, _) = find_closest_point_on_linestring(trail_start, exterior);
    let (end_idx, end_point, _) = find_closest_point_on_linestring(trail_end, exterior);

    // Build two possible paths around the polygon
    let mut path1 = Vec::new();
    let mut path2 = Vec::new();

    // Path 1: Go forward around polygon from start to end
    path1.push(start_point);
    let mut i = (start_idx + 1) % poly_coords.len();
    while i != (end_idx + 1) % poly_coords.len() {
        path1.push(poly_coords[i]);
        i = (i + 1) % poly_coords.len();
    }
    path1.push(end_point);
    for p in trail.iter().rev() {
        path1.push(*p);
    }

    // Path 2: Go backward around polygon from start to end
    path2.push(start_point);
    let mut i = start_idx;
    loop {
        path2.push(poly_coords[i]);
        if i == end_idx {
            break;
        }
        i = if i == 0 { poly_coords.len() - 1 } else { i - 1 };
    }
    path2.push(end_point);
    for p in trail.iter().rev() {
        path2.push(*p);
    }

    // Calculate areas and pick the larger path as new territory
    let area1 = coords_to_polygon(&path1)
        .map(|p| p.unsigned_area())
        .unwrap_or(0.0);
    let area2 = coords_to_polygon(&path2)
        .map(|p| p.unsigned_area())
        .unwrap_or(0.0);

    // Pick the larger polygon as the new territory
    let new_territory = if area1 > area2 {
        coords_to_polygon(&path1).unwrap_or_else(|| polygon.clone())
    } else {
        coords_to_polygon(&path2).unwrap_or_else(|| polygon.clone())
    };

    // The captured area is the DIFFERENCE between new territory and original territory
    // This is the actual newly captured land that should be subtracted from other players
    let captured_polygon = {
        let diff_result = new_territory.difference(polygon);
        let diff_polys: Vec<_> = diff_result.iter().collect();
        println!(
            "[DEBUG] merge_trail: original_area={:.1}, new_area={:.1}, diff_count={}, diff_areas={:?}",
            polygon.unsigned_area(),
            new_territory.unsigned_area(),
            diff_polys.len(),
            diff_polys
                .iter()
                .map(|p| p.unsigned_area())
                .collect::<Vec<_>>()
        );

        // Sanity check: captured area should NOT overlap with original territory
        // If it does, there's a geometry issue
        for (i, diff_poly) in diff_polys.iter().enumerate() {
            let overlap_with_original = calculate_overlap_area(diff_poly, polygon);
            if overlap_with_original > 1.0 {
                println!(
                    "[DEBUG] WARNING: captured_polygon[{}] overlaps with original by {:.1} units!",
                    i, overlap_with_original
                );
            }
        }

        // Get the largest polygon from the difference result (there may be multiple pieces)
        diff_result
            .iter()
            .max_by(|a, b| a.unsigned_area().partial_cmp(&b.unsigned_area()).unwrap())
            .cloned()
            .unwrap_or_else(|| GeoPolygon::new(LineString::new(vec![]), vec![]))
    };

    (new_territory, captured_polygon)
}

/// Calculate approximate overlap area between two polygons using the geo crate
fn calculate_overlap_area(poly_a: &GeoPolygon<f32>, poly_b: &GeoPolygon<f32>) -> f32 {
    // Quick bounding box check first
    let a_rect = poly_a.bounding_rect();
    let b_rect = poly_b.bounding_rect();

    if let (Some(ar), Some(br)) = (a_rect, b_rect)
        && !ar.intersects(&br)
    {
        return 0.0;
    }

    // Use geo's intersection for accurate overlap calculation
    let intersection = poly_a.intersection(poly_b);
    intersection.unsigned_area()
}

/// Check if a point is inside or very close to a polygon (within tolerance)
/// This handles edge cases where the point is exactly on the boundary
fn point_in_or_near_polygon(point: &Coord<f32>, polygon: &GeoPolygon<f32>, tolerance: f32) -> bool {
    // First check if strictly inside
    if polygon.contains(point) {
        return true;
    }

    // Check if close to the polygon boundary (for edge cases)
    let exterior = polygon.exterior();
    let coords: Vec<_> = exterior.coords().collect();
    if coords.len() < 3 {
        return false;
    }

    for i in 0..coords.len() {
        let j = (i + 1) % coords.len();
        if coord_distance_to_segment(point, coords[i], coords[j]) < tolerance {
            return true;
        }
    }

    false
}

/// Subtract one polygon from another, with smarter polygon selection.
/// Returns None if base is completely consumed, Some(remaining) otherwise.
fn subtract_territory(
    base: &GeoPolygon<f32>,
    subtract: &GeoPolygon<f32>,
    player_pos: Option<Coord<f32>>,
    trail_start: Option<Coord<f32>>,
) -> Option<GeoPolygon<f32>> {
    if subtract.exterior().coords().count() < 3 {
        return Some(base.clone());
    }

    // Quick bounding box check
    let base_rect = base.bounding_rect();
    let sub_rect = subtract.bounding_rect();

    if let (Some(br), Some(sr)) = (base_rect, sub_rect)
        && !br.intersects(&sr)
    {
        return Some(base.clone());
    }

    // Perform the difference operation
    let result = base.difference(subtract);

    // Get the resulting polygons
    let polygons: Vec<_> = result.iter().collect();

    println!(
        "[DEBUG] subtract_territory: base_area={:.1}, subtract_area={:.1}, result_count={}, player_pos={:?}, trail_start={:?}",
        base.unsigned_area(),
        subtract.unsigned_area(),
        polygons.len(),
        player_pos,
        trail_start
    );

    if polygons.is_empty() {
        println!("[DEBUG] subtract_territory: result is empty - territory consumed");
        return None;
    }

    if polygons.len() == 1 {
        println!(
            "[DEBUG] subtract_territory: single result polygon, area={:.1}",
            polygons[0].unsigned_area()
        );
        return Some(polygons[0].clone());
    }

    // Log all resulting polygons
    for (i, poly) in polygons.iter().enumerate() {
        let contains_player = player_pos.map(|p| poly.contains(&p)).unwrap_or(false);
        let contains_trail = trail_start.map(|t| poly.contains(&t)).unwrap_or(false);
        println!(
            "[DEBUG] subtract_territory: polygon[{}] area={:.1}, contains_player={}, contains_trail={}",
            i,
            poly.unsigned_area(),
            contains_player,
            contains_trail
        );
    }

    // When we have multiple resulting polygons, we need to pick the right one.
    // This typically happens when territory gets split by a capture.

    // Priority 1: Polygon strictly containing player position
    if let Some(pos) = player_pos {
        for poly in &polygons {
            if poly.contains(&pos) {
                return Some((*poly).clone());
            }
        }
        // Also check with tolerance for edge cases (player on boundary)
        for poly in &polygons {
            if point_in_or_near_polygon(&pos, poly, 5.0) {
                return Some((*poly).clone());
            }
        }
    }

    // Priority 2: Polygon containing trail start point (if trail active)
    if let Some(trail_pt) = trail_start {
        for poly in &polygons {
            if poly.contains(&trail_pt) {
                return Some((*poly).clone());
            }
        }
        // Also check with tolerance
        for poly in &polygons {
            if point_in_or_near_polygon(&trail_pt, poly, 5.0) {
                return Some((*poly).clone());
            }
        }
    }

    // Priority 3: Polygon closest to player position (if provided)
    // This handles cases where player is outside all resulting polygons
    // but we want the piece nearest to them
    if let Some(pos) = player_pos {
        let mut best_poly = None;
        let mut best_dist = f32::MAX;

        for poly in &polygons {
            // Find minimum distance from player to this polygon
            if let Some(centroid) = poly.centroid() {
                let dist = coord_distance(&pos, &coord! { x: centroid.x(), y: centroid.y() });
                if dist < best_dist {
                    best_dist = dist;
                    best_poly = Some(poly);
                }
            }
        }

        if let Some(poly) = best_poly {
            return Some((*poly).clone());
        }
    }

    // Fallback: Largest polygon
    polygons
        .into_iter()
        .max_by(|a, b| a.unsigned_area().partial_cmp(&b.unsigned_area()).unwrap())
        .cloned()
}

/// Filter wall points to only those inside territory
fn filter_wall_to_territory(wall: &[Coord<f32>], territory: &GeoPolygon<f32>) -> Vec<Coord<f32>> {
    if wall.is_empty() {
        return Vec::new();
    }

    let mut result = Vec::new();
    let mut current_segment: Vec<Coord<f32>> = Vec::new();

    for point in wall {
        if territory.contains(point) {
            current_segment.push(*point);
        } else {
            if current_segment.len() >= 2 && current_segment.len() > result.len() {
                result = current_segment.clone();
            }
            current_segment.clear();
        }
    }

    if current_segment.len() >= 2 && current_segment.len() > result.len() {
        result = current_segment;
    }

    result
}

// Simple hash for detecting changes in coordinate data
fn hash_coords(coords: &[Coord<f32>]) -> u64 {
    let mut hash: u64 = coords.len() as u64;
    for (i, c) in coords.iter().enumerate() {
        hash = hash.wrapping_mul(31).wrapping_add((c.x * 100.0) as u64);
        hash = hash.wrapping_mul(31).wrapping_add((c.y * 100.0) as u64);
        if i > 10 {
            break; // Sample first few points for performance
        }
    }
    hash
}

fn hash_walls(walls: &[Vec<Coord<f32>>]) -> u64 {
    let mut hash: u64 = walls.len() as u64;
    for wall in walls {
        hash = hash.wrapping_mul(31).wrapping_add(hash_coords(wall));
    }
    hash
}

// ============================================================================
// PLAYER STRUCT AND RELATED TYPES
// ============================================================================

#[derive(Debug, Clone)]
struct Player {
    id: String,
    name: String,
    x: f32,
    y: f32,
    vx: f32,
    vy: f32,
    angle: f32,
    target_angle: f32,
    color: usize,
    territory: f32,
    trail: LineString<f32>,
    alive: bool,
    is_boosting: bool,
    is_placing_wall: bool,
    current_wall: LineString<f32>,
    wall_budget: f32,
    walls: Vec<LineString<f32>>,
    territory_polygon: GeoPolygon<f32>,
    kills: u32,
    trail_start_point: Option<Coord<f32>>,
}

impl Player {
    fn get_speed(&self) -> f32 {
        if self.is_boosting {
            PLAYER_SPEED * PLAYER_BOOST_MULTIPLIER
        } else {
            PLAYER_SPEED
        }
    }

    fn is_in_own_territory(&self, point: &Coord<f32>) -> bool {
        self.territory_polygon.contains(point)
    }

    fn calculate_territory_area(&self) -> f32 {
        self.territory_polygon.unsigned_area()
    }

    fn near_own_territory(&self, point: &Coord<f32>, distance: f32) -> bool {
        let exterior = self.territory_polygon.exterior();
        let coords: Vec<_> = exterior.coords().collect();
        if coords.len() < 3 {
            return false;
        }
        for i in 0..coords.len() {
            let j = (i + 1) % coords.len();
            if coord_distance_to_segment(point, coords[i], coords[j]) < distance {
                return true;
            }
        }
        false
    }

    fn cleanup_walls_outside_territory(&mut self) {
        let mut new_walls: Vec<LineString<f32>> = Vec::new();
        for wall in &self.walls {
            let wall_coords = linestring_to_coords(wall);
            let filtered = filter_wall_to_territory(&wall_coords, &self.territory_polygon);
            if filtered.len() >= 2 {
                new_walls.push(LineString::new(filtered));
            }
        }
        self.walls = new_walls;
    }

    fn to_client_format(&self) -> ClientPlayer {
        let territory_coords = polygon_to_coords(&self.territory_polygon);
        ClientPlayer {
            id: self.id.clone(),
            name: self.name.clone(),
            x: self.x,
            y: self.y,
            vx: self.vx,
            vy: self.vy,
            angle: self.angle,
            target_angle: self.target_angle,
            color: self.color,
            territory: self.territory,
            trail: linestring_to_coords(&self.trail),
            alive: self.alive,
            is_boosting: self.is_boosting,
            is_placing_wall: self.is_placing_wall,
            current_wall: linestring_to_coords(&self.current_wall),
            wall_budget: self.wall_budget,
            walls: self.walls.iter().map(linestring_to_coords).collect(),
            territories: if territory_coords.len() >= 3 {
                vec![territory_coords]
            } else {
                vec![]
            },
            kills: self.kills,
            trail_start_point: self.trail_start_point,
        }
    }
}

/// Client-facing player struct with Coord<f32> for JSON serialization
/// The geo crate's use-serde feature serializes Coord<f32> as {"x": ..., "y": ...}
#[derive(Debug, Clone, Serialize)]
struct ClientPlayer {
    id: String,
    name: String,
    x: f32,
    y: f32,
    vx: f32,
    vy: f32,
    angle: f32,
    target_angle: f32,
    color: usize,
    territory: f32,
    trail: Vec<Coord<f32>>,
    alive: bool,
    is_boosting: bool,
    is_placing_wall: bool,
    current_wall: Vec<Coord<f32>>,
    wall_budget: f32,
    walls: Vec<Vec<Coord<f32>>>,
    territories: Vec<Vec<Coord<f32>>>,
    kills: u32,
    trail_start_point: Option<Coord<f32>>,
}

// Delta compression - only send changed fields
#[derive(Debug, Clone, Serialize, Default)]
struct DeltaPlayer {
    id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    x: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    y: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    vx: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    vy: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    angle: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    is_boosting: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    is_placing_wall: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    territory: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    wall_budget: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    kills: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    trail: Option<Vec<Coord<f32>>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    trail_start_point: Option<Option<Coord<f32>>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    current_wall: Option<Vec<Coord<f32>>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    walls: Option<Vec<Vec<Coord<f32>>>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    territories: Option<Vec<Vec<Coord<f32>>>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    alive: Option<bool>,
}

// Track last sent state for delta comparison
#[derive(Debug, Clone, Default)]
struct LastSentState {
    x: f32,
    y: f32,
    angle: f32,
    is_boosting: bool,
    is_placing_wall: bool,
    territory: f32,
    wall_budget: f32,
    kills: u32,
    trail_hash: u64,
    trail_len: usize,
    current_wall_hash: u64,
    walls_hash: u64,
    territories_hash: u64,
    alive: bool,
}

impl LastSentState {
    fn from_player(player: &ClientPlayer) -> Self {
        let territories_hash = if !player.territories.is_empty() {
            hash_coords(&player.territories[0])
        } else {
            0
        };

        Self {
            x: player.x,
            y: player.y,
            angle: player.angle,
            is_boosting: player.is_boosting,
            is_placing_wall: player.is_placing_wall,
            territory: player.territory,
            wall_budget: player.wall_budget,
            kills: player.kills,
            trail_hash: hash_coords(&player.trail),
            trail_len: player.trail.len(),
            current_wall_hash: hash_coords(&player.current_wall),
            walls_hash: hash_walls(&player.walls),
            territories_hash,
            alive: player.alive,
        }
    }

    fn compute_delta(&self, current: &ClientPlayer) -> DeltaPlayer {
        let mut delta = DeltaPlayer {
            id: current.id.clone(),
            ..Default::default()
        };

        // Position - use threshold
        let pos_diff = ((current.x - self.x).powi(2) + (current.y - self.y).powi(2)).sqrt();
        if pos_diff > POSITION_THRESHOLD {
            delta.x = Some(current.x);
            delta.y = Some(current.y);
            delta.vx = Some(current.vx);
            delta.vy = Some(current.vy);
        }

        // Angle
        let angle_diff = (current.angle - self.angle).abs();
        if angle_diff > ANGLE_THRESHOLD {
            delta.angle = Some(current.angle);
        }

        // Booleans - always check
        if current.is_boosting != self.is_boosting {
            delta.is_boosting = Some(current.is_boosting);
        }
        if current.is_placing_wall != self.is_placing_wall {
            delta.is_placing_wall = Some(current.is_placing_wall);
        }
        if current.alive != self.alive {
            delta.alive = Some(current.alive);
        }

        // Numeric values with small threshold
        if (current.territory - self.territory).abs() > 0.01 {
            delta.territory = Some(current.territory);
        }
        if (current.wall_budget - self.wall_budget).abs() > 0.5 {
            delta.wall_budget = Some(current.wall_budget);
        }
        if current.kills != self.kills {
            delta.kills = Some(current.kills);
        }

        // Trail - check hash and length
        let trail_hash = hash_coords(&current.trail);
        if trail_hash != self.trail_hash || current.trail.len() != self.trail_len {
            delta.trail = Some(current.trail.clone());
            // Also send trail_start_point when trail changes
            delta.trail_start_point = Some(current.trail_start_point);
        }

        // Current wall
        let current_wall_hash = hash_coords(&current.current_wall);
        if current_wall_hash != self.current_wall_hash {
            delta.current_wall = Some(current.current_wall.clone());
        }

        // Walls
        let walls_hash = hash_walls(&current.walls);
        if walls_hash != self.walls_hash {
            delta.walls = Some(current.walls.clone());
        }

        // Territories
        let territories_hash = if !current.territories.is_empty() {
            hash_coords(&current.territories[0])
        } else {
            0
        };
        if territories_hash != self.territories_hash {
            delta.territories = Some(current.territories.clone());
        }

        delta
    }

    fn has_changes(&self, delta: &DeltaPlayer) -> bool {
        delta.x.is_some()
            || delta.y.is_some()
            || delta.angle.is_some()
            || delta.is_boosting.is_some()
            || delta.is_placing_wall.is_some()
            || delta.territory.is_some()
            || delta.wall_budget.is_some()
            || delta.kills.is_some()
            || delta.trail.is_some()
            || delta.current_wall.is_some()
            || delta.walls.is_some()
            || delta.territories.is_some()
            || delta.alive.is_some()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type")]
enum ClientMessage {
    #[serde(rename = "join")]
    Join { name: String },
    #[serde(rename = "move")]
    Move {
        angle: f32,
        boosting: bool,
        placing_wall: bool,
    },
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type")]
enum ServerMessage {
    #[serde(rename = "init")]
    Init {
        id: String,
        player: ClientPlayer,
        world_radius: f32,
        wall_pixels_per_percent: f32,
    },
    #[serde(rename = "state")]
    State {
        players: HashMap<String, ClientPlayer>,
    },
    #[serde(rename = "delta")]
    Delta {
        players: Vec<DeltaPlayer>,
        removed: Vec<String>,
    },
    #[serde(rename = "player_left")]
    PlayerLeft { id: String },
    #[serde(rename = "died")]
    Died { id: String, reason: String },
    #[serde(rename = "won")]
    Won { id: String, name: String },
}

struct GameState {
    players: HashMap<String, Player>,
}

impl GameState {
    fn new() -> Self {
        println!("[DEBUG] Creating polygon-based game state with delta compression");
        Self {
            players: HashMap::new(),
        }
    }

    fn find_spawn_location(&self) -> Option<(f32, f32, f32)> {
        let mut rng = rand::rng();
        let spawn_radius = WORLD_RADIUS * 0.6;
        let min_distance = INITIAL_TERRITORY_RADIUS * 3.0;

        for attempt in 0..100 {
            let angle = rng.random_range(0.0..std::f32::consts::TAU);
            let r = rng.random_range(300.0..spawn_radius);
            let x = r * angle.cos();
            let y = r * angle.sin();

            if x * x + y * y > (WORLD_RADIUS - 400.0).powi(2) {
                continue;
            }

            let spawn_coord = coord! { x: x, y: y };
            let mut clear = true;

            for player in self.players.values() {
                let player_coord = coord! { x: player.x, y: player.y };
                let dist = coord_distance(&spawn_coord, &player_coord);
                if dist < min_distance {
                    clear = false;
                    break;
                }
                if player.is_in_own_territory(&spawn_coord) {
                    clear = false;
                    break;
                }
                let spawn_territory =
                    create_circle_linestring(spawn_coord, INITIAL_TERRITORY_RADIUS, 16);
                for c in spawn_territory.coords() {
                    if player.is_in_own_territory(c) {
                        clear = false;
                        break;
                    }
                }
                if !clear {
                    break;
                }
            }

            if clear {
                let start_angle = rng.random_range(0.0..std::f32::consts::TAU);
                println!(
                    "[DEBUG] Spawn at ({:.0}, {:.0}) after {} attempts",
                    x,
                    y,
                    attempt + 1
                );
                return Some((x, y, start_angle));
            }
        }

        println!("[DEBUG] Could not find spawn location after 100 attempts");
        None
    }

    fn add_player(&mut self, id: String, name: String) -> Option<Player> {
        let (x, y, start_angle) = self.find_spawn_location()?;

        let used_colors: Vec<usize> = self.players.values().map(|p| p.color).collect();
        let mut rng = rand::rng();
        let mut color = rng.random_range(0..8);

        for candidate in 0..8 {
            if !used_colors.contains(&candidate) {
                color = candidate;
                break;
            }
        }

        let center = coord! { x: x, y: y };
        let initial_territory_ls = create_circle_linestring(center, INITIAL_TERRITORY_RADIUS, 48);
        let initial_territory = GeoPolygon::new(initial_territory_ls, vec![]);

        let territory_area = initial_territory.unsigned_area();
        let territory_percent = (territory_area / WORLD_AREA) * 100.0;

        let player = Player {
            id: id.clone(),
            name: name.clone(),
            x,
            y,
            vx: start_angle.cos() * PLAYER_SPEED,
            vy: start_angle.sin() * PLAYER_SPEED,
            angle: start_angle,
            target_angle: start_angle,
            color,
            territory: territory_percent,
            trail: LineString::new(vec![]),
            alive: true,
            is_boosting: false,
            is_placing_wall: false,
            current_wall: LineString::new(vec![]),
            wall_budget: INITIAL_WALL_BUDGET + territory_percent * WALL_PIXELS_PER_PERCENT,
            walls: Vec::new(),
            territory_polygon: initial_territory,
            kills: 0,
            trail_start_point: None,
        };

        println!(
            "[DEBUG] Added '{}' with {:.2}% territory, {:.0}px walls",
            name, player.territory, player.wall_budget
        );

        self.players.insert(id, player.clone());
        Some(player)
    }

    fn remove_player(&mut self, id: &str) {
        if let Some(player) = self.players.remove(id) {
            println!("[DEBUG] Removed '{}'", player.name);
        }
    }

    fn update(&mut self) -> (Option<String>, Vec<(String, String)>) {
        let player_ids: Vec<String> = self.players.keys().cloned().collect();
        let mut deaths: Vec<(String, String)> = Vec::new();
        // (capturer_id, new_territory, captured_area_polygon)
        let mut territory_captures: Vec<(String, GeoPolygon<f32>, GeoPolygon<f32>)> = Vec::new();

        for id in &player_ids {
            let (old_x, old_y, new_x, new_y, territory_clone, is_boosting) = {
                let player = match self.players.get_mut(id) {
                    Some(p) if p.alive => p,
                    _ => continue,
                };

                let mut angle_diff = player.target_angle - player.angle;
                while angle_diff > std::f32::consts::PI {
                    angle_diff -= std::f32::consts::TAU;
                }
                while angle_diff < -std::f32::consts::PI {
                    angle_diff += std::f32::consts::TAU;
                }

                let turn = angle_diff.clamp(-MAX_TURN_SPEED, MAX_TURN_SPEED);
                player.angle += turn;

                let speed = player.get_speed();
                player.vx = player.angle.cos() * speed;
                player.vy = player.angle.sin() * speed;

                let old_x = player.x;
                let old_y = player.y;
                let mut new_x = player.x + player.vx;
                let mut new_y = player.y + player.vy;

                let dist = (new_x * new_x + new_y * new_y).sqrt();
                if dist > WORLD_RADIUS - PLAYER_SIZE {
                    let nx = new_x / dist;
                    let ny = new_y / dist;
                    let dot = player.vx * nx + player.vy * ny;
                    if dot > 0.0 {
                        player.vx -= dot * nx * 1.1;
                        player.vy -= dot * ny * 1.1;
                        player.angle = player.vy.atan2(player.vx);
                        player.target_angle = player.angle;
                    }
                    let scale = (WORLD_RADIUS - PLAYER_SIZE - 1.0) / dist;
                    new_x *= scale;
                    new_y *= scale;
                }

                (
                    old_x,
                    old_y,
                    new_x,
                    new_y,
                    player.territory_polygon.clone(),
                    player.is_boosting,
                )
            };

            let old_pos = coord! { x: old_x, y: old_y };
            let new_pos = coord! { x: new_x, y: new_y };
            let mut hit_wall = false;
            let mut push_direction = (0.0f32, 0.0f32);

            for other_id in &player_ids {
                if let Some(other) = self.players.get(other_id) {
                    for wall in &other.walls {
                        let coords: Vec<Coord<f32>> = wall.coords().cloned().collect();
                        for i in 0..coords.len().saturating_sub(1) {
                            let p1 = coords[i];
                            let p2 = coords[i + 1];
                            if segments_intersect(&old_pos, &new_pos, &p1, &p2) {
                                hit_wall = true;
                                let wx = p2.x - p1.x;
                                let wy = p2.y - p1.y;
                                let len = (wx * wx + wy * wy).sqrt();
                                if len > 0.001 {
                                    let nx = -wy / len;
                                    let ny = wx / len;
                                    let to_old_x = old_x - p1.x;
                                    let to_old_y = old_y - p1.y;
                                    let side = to_old_x * nx + to_old_y * ny;
                                    if side > 0.0 {
                                        push_direction = (nx, ny);
                                    } else {
                                        push_direction = (-nx, -ny);
                                    }
                                }
                                break;
                            }
                            let dist = coord_distance_to_segment(&new_pos, &p1, &p2);
                            if dist < WALL_COLLISION_DISTANCE {
                                hit_wall = true;
                                let wx = p2.x - p1.x;
                                let wy = p2.y - p1.y;
                                let len = (wx * wx + wy * wy).sqrt();
                                if len > 0.001 {
                                    let nx = -wy / len;
                                    let ny = wx / len;
                                    let to_new_x = new_x - p1.x;
                                    let to_new_y = new_y - p1.y;
                                    let side = to_new_x * nx + to_new_y * ny;
                                    if side > 0.0 {
                                        push_direction = (nx, ny);
                                    } else {
                                        push_direction = (-nx, -ny);
                                    }
                                }
                            }
                        }
                        if hit_wall {
                            break;
                        }
                    }
                }
                if hit_wall {
                    break;
                }
            }

            if let Some(player) = self.players.get_mut(id) {
                if hit_wall {
                    let push_dist = WALL_COLLISION_DISTANCE * 1.5;
                    player.x = old_x + push_direction.0 * push_dist;
                    player.y = old_y + push_direction.1 * push_dist;

                    let dot = player.vx * push_direction.0 + player.vy * push_direction.1;
                    if dot < 0.0 {
                        player.vx -= 2.0 * dot * push_direction.0;
                        player.vy -= 2.0 * dot * push_direction.1;
                    }

                    player.angle = player.vy.atan2(player.vx);
                    player.target_angle = player.angle;
                } else {
                    player.x = new_x;
                    player.y = new_y;
                }

                let current_coord = coord! { x: player.x, y: player.y };
                let is_in_territory = player.is_in_own_territory(&current_coord);
                let near_territory = player.near_own_territory(&current_coord, 25.0);

                if is_boosting && player.territory > MIN_TERRITORY_PERCENT {
                    let drain = BOOST_TERRITORY_DRAIN;
                    player.territory -= drain;

                    if player.territory > MIN_TERRITORY_PERCENT {
                        let anchor = player.trail_start_point.as_ref();
                        let shrink_amount = 0.1;
                        player.territory_polygon =
                            shrink_polygon(&player.territory_polygon, shrink_amount, anchor);

                        player.cleanup_walls_outside_territory();

                        let total_area = player.calculate_territory_area();
                        player.territory = (total_area / WORLD_AREA) * 100.0;
                    }
                }

                if player.is_placing_wall && is_in_territory {
                    let wall_cost = linestring_last(&player.current_wall)
                        .map(|last| coord_distance(&current_coord, &last))
                        .unwrap_or(0.0);

                    if player.wall_budget >= wall_cost
                        && (linestring_is_empty(&player.current_wall) || wall_cost > 10.0)
                    {
                        linestring_push(&mut player.current_wall, current_coord);
                        player.wall_budget -= wall_cost;
                    }
                } else if !player.is_placing_wall && !linestring_is_empty(&player.current_wall) {
                    if linestring_len(&player.current_wall) >= 2 {
                        player.walls.push(player.current_wall.clone());
                    }
                    linestring_clear(&mut player.current_wall);
                }

                if is_in_territory && linestring_is_empty(&player.trail) {
                    player.trail_start_point = None;
                } else if (is_in_territory || near_territory) && !linestring_is_empty(&player.trail)
                {
                    if linestring_len(&player.trail) > 3 {
                        let (end_point, _) = find_closest_point_on_territory(
                            &current_coord,
                            &player.territory_polygon,
                        );

                        let mut trail_coords = linestring_to_coords(&player.trail);
                        trail_coords.push(end_point);

                        if let Some(start_pt) = player.trail_start_point {
                            trail_coords.insert(0, start_pt);
                        }

                        linestring_clear(&mut player.trail);
                        player.trail_start_point = None;

                        let (new_territory, captured_area) =
                            merge_trail_with_polygon(&trail_coords, &player.territory_polygon);

                        // The captured_area is the smaller polygon (the piece that was cut off)
                        // This is what we subtract from other players' territories
                        territory_captures.push((id.clone(), new_territory, captured_area));
                    } else {
                        linestring_clear(&mut player.trail);
                        player.trail_start_point = None;
                    }
                } else if !is_in_territory {
                    if linestring_is_empty(&player.trail) {
                        let old_coord = coord! { x: old_x, y: old_y };
                        let (boundary_point, _) =
                            find_closest_point_on_territory(&old_coord, &territory_clone);
                        player.trail_start_point = Some(boundary_point);
                        linestring_push(&mut player.trail, boundary_point);
                        linestring_push(&mut player.trail, current_coord);
                    } else if let Some(last) = linestring_last(&player.trail)
                        && coord_distance(&current_coord, &last) > TRAIL_POINT_DISTANCE
                    {
                        linestring_push(&mut player.trail, current_coord);
                    }
                }
            }
        }

        let mut kills_by_capture: Vec<(String, String)> = Vec::new();

        for (capturer_id, new_territory, captured_area) in territory_captures {
            if let Some(capturer) = self.players.get_mut(&capturer_id) {
                capturer.territory_polygon = new_territory.clone();

                let total_area = capturer.calculate_territory_area();
                let old_territory = capturer.territory;
                capturer.territory = (total_area / WORLD_AREA) * 100.0;

                if capturer.territory > old_territory {
                    let gained = capturer.territory - old_territory;
                    capturer.wall_budget += gained * WALL_PIXELS_PER_PERCENT;
                }

                let captured_coords = polygon_to_coords(&captured_area);
                println!(
                    "[DEBUG] '{}' captured! Now {:.2}%, captured_area has {} points, area={:.1}",
                    capturer.name,
                    capturer.territory,
                    captured_coords.len(),
                    polygon_area(&captured_area)
                );
            }

            // Skip if captured_area is empty or too small
            let captured_coords = polygon_to_coords(&captured_area);
            if captured_coords.len() < 3 {
                println!("[DEBUG] Skipping capture processing - captured_area has < 3 points");
                continue;
            }

            let capturer_name = self
                .players
                .get(&capturer_id)
                .map(|p| p.name.clone())
                .unwrap_or_else(|| "?".to_string());

            for other_id in &player_ids {
                if other_id == &capturer_id {
                    continue;
                }

                if let Some(other) = self.players.get_mut(other_id) {
                    if !other.alive {
                        continue;
                    }

                    // Check if territories overlap using geo's intersection
                    let intersection_result = captured_area.intersection(&other.territory_polygon);
                    let intersection_polys: Vec<_> = intersection_result.iter().collect();

                    // Skip if no overlap
                    if intersection_polys.is_empty() {
                        continue;
                    }

                    let overlap_area = intersection_result.unsigned_area();
                    if overlap_area < 1.0 {
                        // Negligible overlap (less than 1 square unit) - skip
                        continue;
                    }

                    let other_area = other.territory_polygon.unsigned_area();

                    // Use the largest intersection polygon for subtraction
                    let subtract_poly = intersection_polys
                        .iter()
                        .max_by(|a, b| a.unsigned_area().partial_cmp(&b.unsigned_area()).unwrap())
                        .cloned()
                        .unwrap();

                    println!(
                        "[DEBUG] '{}' territory overlaps with capture by {:.1} units, subtracting",
                        other.name, overlap_area
                    );

                    // Subtract the intersection from the other player's territory
                    let player_pos = Some(coord! { x: other.x, y: other.y });
                    match subtract_territory(
                        &other.territory_polygon,
                        subtract_poly,
                        player_pos,
                        other.trail_start_point,
                    ) {
                        None => {
                            // Territory completely consumed
                            kills_by_capture.push((capturer_id.clone(), other_id.clone()));
                            println!(
                                "[DEBUG] '{}' territory completely consumed by '{}'!",
                                other.name, capturer_name
                            );
                        }
                        Some(remaining) => {
                            let new_area = remaining.unsigned_area();
                            let remaining_coords = polygon_to_coords(&remaining);

                            if remaining_coords.len() < 3 || new_area < 100.0 {
                                // Territory too small to be valid - player dies
                                kills_by_capture.push((capturer_id.clone(), other_id.clone()));
                                println!(
                                    "[DEBUG] '{}' territory reduced to nothing by '{}'!",
                                    other.name, capturer_name
                                );
                            } else {
                                // Update their territory
                                other.territory_polygon = remaining;
                                other.territory = (new_area / WORLD_AREA) * 100.0;
                                other.cleanup_walls_outside_territory();
                                println!(
                                    "[DEBUG] '{}' territory now {:.2}% (was {:.2}%)",
                                    other.name,
                                    other.territory,
                                    (other_area / WORLD_AREA) * 100.0
                                );
                            }
                        }
                    }
                }
            }
        }

        for (killer_id, victim_id) in kills_by_capture {
            let killer_name = self
                .players
                .get(&killer_id)
                .map(|p| p.name.clone())
                .unwrap_or_else(|| "?".to_string());

            if let Some(victim) = self.players.get_mut(&victim_id) {
                victim.alive = false;
            }
            deaths.push((
                victim_id.clone(),
                format!("Territory consumed by {killer_name}!"),
            ));

            if let Some(killer) = self.players.get_mut(&killer_id) {
                killer.kills += 1;
                println!(
                    "[DEBUG] '{}' got a kill by capture! Total: {}",
                    killer.name, killer.kills
                );
            }
        }

        deaths.extend(self.check_collisions());

        for id in self
            .players
            .iter()
            .filter(|(_, p)| !p.alive)
            .map(|(id, _)| id.clone())
            .collect::<Vec<_>>()
        {
            self.remove_player(&id);
        }

        for id in &player_ids {
            if let Some(player) = self.players.get(id)
                && player.territory >= WIN_TERRITORY_PERCENT
            {
                return (Some(id.clone()), deaths);
            }
        }

        (None, deaths)
    }

    fn check_collisions(&mut self) -> Vec<(String, String)> {
        let mut deaths = Vec::new();
        let mut killers: Vec<(String, String)> = Vec::new();
        let player_ids: Vec<String> = self.players.keys().cloned().collect();

        for id in &player_ids {
            if let Some(player) = self.players.get(id) {
                if !player.alive || linestring_len(&player.trail) < MIN_TRAIL_LENGTH_FOR_COLLISION {
                    continue;
                }
                let current = coord! { x: player.x, y: player.y };
                let trail_coords: Vec<Coord<f32>> = player.trail.coords().cloned().collect();
                for trail_coord in trail_coords
                    .iter()
                    .take(trail_coords.len().saturating_sub(10))
                {
                    if coord_distance(&current, trail_coord) < TRAIL_COLLISION_DISTANCE {
                        deaths.push((id.clone(), "Hit your own trail!".to_string()));
                        break;
                    }
                }
            }
        }

        for hitter_id in &player_ids {
            if deaths.iter().any(|(d, _)| d == hitter_id) {
                continue;
            }
            if let Some(hitter) = self.players.get(hitter_id) {
                if !hitter.alive {
                    continue;
                }
                let current = coord! { x: hitter.x, y: hitter.y };

                for trail_owner_id in &player_ids {
                    if hitter_id == trail_owner_id {
                        continue;
                    }
                    if deaths.iter().any(|(d, _)| d == trail_owner_id) {
                        continue;
                    }

                    if let Some(trail_owner) = self.players.get(trail_owner_id) {
                        if !trail_owner.alive || linestring_len(&trail_owner.trail) < 3 {
                            continue;
                        }

                        for trail_coord in trail_owner.trail.coords() {
                            if coord_distance(&current, trail_coord) < TRAIL_COLLISION_DISTANCE {
                                deaths.push((
                                    trail_owner_id.clone(),
                                    format!("Trail hit by {}!", hitter.name),
                                ));
                                killers.push((hitter_id.clone(), trail_owner_id.clone()));
                                break;
                            }
                        }
                    }
                }
            }
        }

        for (id, _) in &deaths {
            if let Some(player) = self.players.get_mut(id) {
                player.alive = false;
            }
        }

        for (killer_id, _) in &killers {
            if let Some(killer) = self.players.get_mut(killer_id) {
                killer.kills += 1;
                println!(
                    "[DEBUG] '{}' got a kill! Total: {}",
                    killer.name, killer.kills
                );
            }
        }

        deaths
    }
}

type GameStateArc = Arc<RwLock<GameState>>;
type Clients = Arc<RwLock<HashMap<String, mpsc::UnboundedSender<String>>>>;
type ClientStates = Arc<RwLock<HashMap<String, HashMap<String, LastSentState>>>>;

#[tokio::main]
async fn main() {
    println!("===========================================");
    println!("  TERRITORY v5.0 - PIXI + DELTA COMPRESS");
    println!("===========================================");

    let game_state = Arc::new(RwLock::new(GameState::new()));
    let clients: Clients = Arc::new(RwLock::new(HashMap::new()));
    let client_states: ClientStates = Arc::new(RwLock::new(HashMap::new()));

    let gs = game_state.clone();
    let cl = clients.clone();
    let cs = client_states.clone();
    tokio::spawn(async move {
        game_loop(gs, cl, cs).await;
    });

    let gs = game_state.clone();
    let cl = clients.clone();
    let cs = client_states.clone();
    tokio::spawn(async move {
        let listener = tokio::net::TcpListener::bind("0.0.0.0:8080").await.unwrap();
        println!("[SERVER] WebSocket on :8080");
        while let Ok((stream, _)) = listener.accept().await {
            tokio::spawn(handle_connection(
                stream,
                gs.clone(),
                cl.clone(),
                cs.clone(),
            ));
        }
    });

    tokio::spawn(async move {
        let listener = tokio::net::TcpListener::bind("0.0.0.0:3000").await.unwrap();
        println!("[SERVER] HTTP on :3000");
        while let Ok((stream, _)) = listener.accept().await {
            tokio::spawn(handle_http(stream));
        }
    });

    println!("[SERVER] Ready at http://localhost:3000");
    loop {
        tokio::time::sleep(tokio::time::Duration::from_secs(3600)).await;
    }
}

async fn handle_http(stream: tokio::net::TcpStream) {
    let mut buf = [0; 2048];
    let mut stream_clone = stream;

    let n = match stream_clone.read(&mut buf).await {
        Ok(n) => n,
        Err(_) => return,
    };

    let req = String::from_utf8_lossy(&buf[..n]);

    if req.contains("GET /ws") && req.contains("Upgrade: websocket") {
        return;
    }

    let (content, ctype) = if req.contains("GET /game.js") {
        (GAME_JS, "application/javascript")
    } else {
        (INDEX_HTML, "text/html")
    };

    let resp = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: {}\r\nContent-Length: {}\r\n\r\n{}",
        ctype,
        content.len(),
        content
    );
    let _ = stream_clone.write_all(resp.as_bytes()).await;
}

async fn game_loop(game_state: GameStateArc, clients: Clients, client_states: ClientStates) {
    let mut interval = tokio::time::interval(tokio::time::Duration::from_millis(16));
    let mut frame_count: u32 = 0;

    loop {
        interval.tick().await;
        frame_count = frame_count.wrapping_add(1);

        let (winner, deaths) = {
            let mut state = game_state.write().await;
            state.update()
        };

        for (pid, reason) in deaths {
            let msg = ServerMessage::Died {
                id: pid.clone(),
                reason,
            };
            if let Ok(json) = serde_json::to_string(&msg)
                && let Some(tx) = clients.read().await.get(&pid)
            {
                let _ = tx.send(json);
            }
        }

        if let Some(wid) = winner {
            let state = game_state.read().await;
            if let Some(p) = state.players.get(&wid) {
                let msg = ServerMessage::Won {
                    id: wid,
                    name: p.name.clone(),
                };
                if let Ok(json) = serde_json::to_string(&msg) {
                    for tx in clients.read().await.values() {
                        let _ = tx.send(json.clone());
                    }
                }
            }
        }

        let state = game_state.read().await;
        let client_players: HashMap<String, ClientPlayer> = state
            .players
            .iter()
            .map(|(id, p)| (id.clone(), p.to_client_format()))
            .collect();

        let is_full_state = frame_count.is_multiple_of(FULL_STATE_INTERVAL);

        // Get current player IDs
        let current_player_ids: Vec<String> = client_players.keys().cloned().collect();

        // Send to each client
        let clients_lock = clients.read().await;
        let mut client_states_lock = client_states.write().await;

        for (client_id, tx) in clients_lock.iter() {
            // Get or create state tracking for this client
            let states = client_states_lock
                .entry(client_id.clone())
                .or_insert_with(HashMap::new);

            if is_full_state {
                // Send full state and update tracking
                let msg = ServerMessage::State {
                    players: client_players.clone(),
                };
                if let Ok(json) = serde_json::to_string(&msg) {
                    let _ = tx.send(json);
                }

                // Update last sent states
                for (pid, player) in &client_players {
                    states.insert(pid.clone(), LastSentState::from_player(player));
                }
            } else {
                // Compute and send deltas
                let mut deltas: Vec<DeltaPlayer> = Vec::new();
                let mut removed: Vec<String> = Vec::new();

                // Check for removed players
                let tracked_ids: Vec<String> = states.keys().cloned().collect();
                for tracked_id in tracked_ids {
                    if !current_player_ids.contains(&tracked_id) {
                        removed.push(tracked_id.clone());
                        states.remove(&tracked_id);
                    }
                }

                // Compute deltas for each player
                // Get this client's position for distance-based throttling
                let client_pos = client_players.get(client_id).map(|p| (p.x, p.y));

                for (pid, player) in &client_players {
                    // Distance-based throttling for other players
                    let is_self = pid == client_id;
                    let should_send = if is_self {
                        true // Always send self updates
                    } else if let Some((cx, cy)) = client_pos {
                        let dist = ((player.x - cx).powi(2) + (player.y - cy).powi(2)).sqrt();
                        if dist > DISTANT_PLAYER_THRESHOLD {
                            // Only send distant player updates every N frames
                            frame_count.is_multiple_of(DISTANT_PLAYER_UPDATE_INTERVAL)
                        } else {
                            true
                        }
                    } else {
                        true
                    };

                    if !should_send {
                        continue;
                    }

                    if let Some(last_state) = states.get(pid) {
                        let delta = last_state.compute_delta(player);
                        if last_state.has_changes(&delta) {
                            deltas.push(delta);
                            states.insert(pid.clone(), LastSentState::from_player(player));
                        }
                    } else {
                        // New player - need full data, send as delta with all fields
                        let delta = DeltaPlayer {
                            id: player.id.clone(),
                            x: Some(player.x),
                            y: Some(player.y),
                            vx: Some(player.vx),
                            vy: Some(player.vy),
                            angle: Some(player.angle),
                            is_boosting: Some(player.is_boosting),
                            is_placing_wall: Some(player.is_placing_wall),
                            territory: Some(player.territory),
                            wall_budget: Some(player.wall_budget),
                            kills: Some(player.kills),
                            trail: Some(player.trail.clone()),
                            trail_start_point: Some(player.trail_start_point),
                            current_wall: Some(player.current_wall.clone()),
                            walls: Some(player.walls.clone()),
                            territories: Some(player.territories.clone()),
                            alive: Some(player.alive),
                        };
                        deltas.push(delta);
                        states.insert(pid.clone(), LastSentState::from_player(player));
                    }
                }

                // Only send if there are changes
                if !deltas.is_empty() || !removed.is_empty() {
                    let msg = ServerMessage::Delta {
                        players: deltas,
                        removed,
                    };
                    if let Ok(json) = serde_json::to_string(&msg) {
                        let _ = tx.send(json);
                    }
                }
            }
        }
    }
}

async fn handle_connection(
    stream: tokio::net::TcpStream,
    game_state: GameStateArc,
    clients: Clients,
    client_states: ClientStates,
) {
    let ws = match accept_async(stream).await {
        Ok(ws) => ws,
        Err(_) => return,
    };

    let (mut sender, mut receiver) = ws.split();
    let (tx, mut rx) = mpsc::unbounded_channel::<String>();
    let mut player_id: Option<String> = None;

    tokio::spawn(async move {
        while let Some(msg) = rx.recv().await {
            if sender.send(Message::Text(msg.into())).await.is_err() {
                break;
            }
        }
    });

    while let Some(Ok(Message::Text(text))) = receiver.next().await {
        if let Ok(msg) = serde_json::from_str::<ClientMessage>(&text) {
            match msg {
                ClientMessage::Join { name } => {
                    let id = format!("p_{}", rand::random::<u32>());
                    let mut state = game_state.write().await;
                    if let Some(player) = state.add_player(id.clone(), name) {
                        let init = ServerMessage::Init {
                            id: id.clone(),
                            player: player.to_client_format(),
                            world_radius: WORLD_RADIUS,
                            wall_pixels_per_percent: WALL_PIXELS_PER_PERCENT,
                        };
                        if let Ok(json) = serde_json::to_string(&init) {
                            let _ = tx.send(json);
                        }
                        clients.write().await.insert(id.clone(), tx.clone());
                        player_id = Some(id);
                    }
                }
                ClientMessage::Move {
                    angle,
                    boosting,
                    placing_wall,
                } => {
                    if let Some(id) = &player_id {
                        let mut state = game_state.write().await;
                        if let Some(p) = state.players.get_mut(id) {
                            p.target_angle = angle;
                            p.is_boosting = boosting;
                            p.is_placing_wall = placing_wall;
                        }
                    }
                }
            }
        }
    }

    if let Some(id) = player_id {
        game_state.write().await.remove_player(&id);
        clients.write().await.remove(&id);
        client_states.write().await.remove(&id);
        let msg = ServerMessage::PlayerLeft { id: id.clone() };
        if let Ok(json) = serde_json::to_string(&msg) {
            for tx in clients.read().await.values() {
                let _ = tx.send(json.clone());
            }
        }
    }
}

const INDEX_HTML: &str = include_str!("../index.html");
const GAME_JS: &str = include_str!("../game.js");
