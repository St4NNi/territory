use futures_util::{SinkExt, StreamExt};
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

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Point {
    x: f32,
    y: f32,
}

impl Point {
    fn new(x: f32, y: f32) -> Self {
        Self { x, y }
    }

    fn distance_to(&self, other: &Point) -> f32 {
        let dx = self.x - other.x;
        let dy = self.y - other.y;
        (dx * dx + dy * dy).sqrt()
    }

    fn distance_to_segment(&self, p1: &Point, p2: &Point) -> f32 {
        let dx = p2.x - p1.x;
        let dy = p2.y - p1.y;
        let len_sq = dx * dx + dy * dy;

        if len_sq < 0.001 {
            return self.distance_to(p1);
        }

        let t = ((self.x - p1.x) * dx + (self.y - p1.y) * dy) / len_sq;
        let t = t.max(0.0).min(1.0);

        let closest = Point::new(p1.x + t * dx, p1.y + t * dy);
        self.distance_to(&closest)
    }
}

fn polygon_area(polygon: &[Point]) -> f32 {
    if polygon.len() < 3 {
        return 0.0;
    }
    let mut area = 0.0;
    let n = polygon.len();
    for i in 0..n {
        let j = (i + 1) % n;
        area += polygon[i].x * polygon[j].y;
        area -= polygon[j].x * polygon[i].y;
    }
    (area / 2.0).abs()
}

fn point_in_polygon(point: &Point, polygon: &[Point]) -> bool {
    if polygon.len() < 3 {
        return false;
    }

    let mut inside = false;
    let mut j = polygon.len() - 1;

    for i in 0..polygon.len() {
        if ((polygon[i].y > point.y) != (polygon[j].y > point.y))
            && (point.x
                < (polygon[j].x - polygon[i].x) * (point.y - polygon[i].y)
                    / (polygon[j].y - polygon[i].y)
                    + polygon[i].x)
        {
            inside = !inside;
        }
        j = i;
    }

    inside
}

fn create_circle_polygon(center: &Point, radius: f32, segments: usize) -> Vec<Point> {
    let mut points = Vec::with_capacity(segments);
    for i in 0..segments {
        let angle = (i as f32 / segments as f32) * std::f32::consts::TAU;
        points.push(Point::new(
            center.x + radius * angle.cos(),
            center.y + radius * angle.sin(),
        ));
    }
    points
}

fn segments_intersect(p1: &Point, p2: &Point, p3: &Point, p4: &Point) -> bool {
    let d1 = direction(p3, p4, p1);
    let d2 = direction(p3, p4, p2);
    let d3 = direction(p1, p2, p3);
    let d4 = direction(p1, p2, p4);

    if ((d1 > 0.0 && d2 < 0.0) || (d1 < 0.0 && d2 > 0.0))
        && ((d3 > 0.0 && d4 < 0.0) || (d3 < 0.0 && d4 > 0.0))
    {
        return true;
    }

    if d1.abs() < 0.001 && on_segment(p3, p4, p1) {
        return true;
    }
    if d2.abs() < 0.001 && on_segment(p3, p4, p2) {
        return true;
    }
    if d3.abs() < 0.001 && on_segment(p1, p2, p3) {
        return true;
    }
    if d4.abs() < 0.001 && on_segment(p1, p2, p4) {
        return true;
    }

    false
}

fn direction(p1: &Point, p2: &Point, p3: &Point) -> f32 {
    (p3.x - p1.x) * (p2.y - p1.y) - (p2.x - p1.x) * (p3.y - p1.y)
}

fn on_segment(p1: &Point, p2: &Point, p: &Point) -> bool {
    p.x >= p1.x.min(p2.x) - 0.1
        && p.x <= p1.x.max(p2.x) + 0.1
        && p.y >= p1.y.min(p2.y) - 0.1
        && p.y <= p1.y.max(p2.y) + 0.1
}

fn find_closest_point_on_polygon(point: &Point, polygon: &[Point]) -> (usize, Point, f32) {
    let mut best_idx = 0;
    let mut best_point = polygon[0].clone();
    let mut best_dist = f32::MAX;

    for i in 0..polygon.len() {
        let j = (i + 1) % polygon.len();
        let p1 = &polygon[i];
        let p2 = &polygon[j];

        let dx = p2.x - p1.x;
        let dy = p2.y - p1.y;
        let len_sq = dx * dx + dy * dy;

        let t = if len_sq < 0.001 {
            0.0
        } else {
            ((point.x - p1.x) * dx + (point.y - p1.y) * dy) / len_sq
        };
        let t = t.max(0.0).min(1.0);

        let closest = Point::new(p1.x + t * dx, p1.y + t * dy);
        let dist = point.distance_to(&closest);

        if dist < best_dist {
            best_dist = dist;
            best_point = closest;
            best_idx = i;
        }
    }

    (best_idx, best_point, best_dist)
}

fn polygon_centroid(polygon: &[Point]) -> Point {
    if polygon.is_empty() {
        return Point::new(0.0, 0.0);
    }
    let mut cx = 0.0;
    let mut cy = 0.0;
    for p in polygon {
        cx += p.x;
        cy += p.y;
    }
    Point::new(cx / polygon.len() as f32, cy / polygon.len() as f32)
}

// Check if a polygon is self-intersecting (indicates it may have been split)
fn polygon_is_self_intersecting(polygon: &[Point]) -> bool {
    if polygon.len() < 4 {
        return false;
    }

    for i in 0..polygon.len() {
        let i_next = (i + 1) % polygon.len();
        for j in (i + 2)..polygon.len() {
            // Skip adjacent edges
            if j == polygon.len() - 1 && i == 0 {
                continue;
            }
            let j_next = (j + 1) % polygon.len();

            if segments_intersect(&polygon[i], &polygon[i_next], &polygon[j], &polygon[j_next]) {
                return true;
            }
        }
    }
    false
}

// Extract the largest connected component of a polygon that contains a specific point
// Returns the polygon if no split is detected, or the component containing the point
fn extract_component_containing_point(polygon: &[Point], point: &Point) -> Vec<Point> {
    if polygon.len() < 3 {
        return polygon.to_vec();
    }

    // If the point is inside the polygon and polygon isn't self-intersecting, return as-is
    if point_in_polygon(point, polygon) && !polygon_is_self_intersecting(polygon) {
        return polygon.to_vec();
    }

    // If self-intersecting, try to find valid sub-regions
    // For now, use a simple approach: shrink polygon towards the player position
    // and keep only points reachable from player

    // Find the closest point on the polygon to the player
    let (_, _closest, _) = find_closest_point_on_polygon(point, polygon);

    // Build a new polygon by flood-filling from the player's closest point
    // Simple approach: walk the polygon and collect points until we form a valid region

    // Actually, for robustness, let's just ensure the polygon is valid
    // by removing any self-intersections
    let cleaned = remove_self_intersections(polygon);

    if cleaned.len() >= 3 && point_in_polygon(point, &cleaned) {
        return cleaned;
    }

    // If player is not inside, find the closest valid region
    // For now, return the largest simple sub-polygon
    if cleaned.len() >= 3 {
        return cleaned;
    }

    polygon.to_vec()
}

// Remove self-intersections from a polygon by keeping only the outer boundary
fn remove_self_intersections(polygon: &[Point]) -> Vec<Point> {
    if polygon.len() < 4 {
        return polygon.to_vec();
    }

    // Find self-intersection points
    let mut intersections: Vec<(usize, usize, Point)> = Vec::new();

    for i in 0..polygon.len() {
        let i_next = (i + 1) % polygon.len();
        for j in (i + 2)..polygon.len() {
            if j == polygon.len() - 1 && i == 0 {
                continue;
            }
            let j_next = (j + 1) % polygon.len();

            if let Some((pt, _)) = line_intersection_with_t(
                &polygon[i],
                &polygon[i_next],
                &polygon[j],
                &polygon[j_next],
            ) {
                intersections.push((i, j, pt));
            }
        }
    }

    if intersections.is_empty() {
        return polygon.to_vec();
    }

    // If there are intersections, try to extract the larger loop
    // Take the first intersection and split
    let (i, j, _) = &intersections[0];

    // Create two potential loops
    let loop1: Vec<Point> = polygon[0..=*i]
        .iter()
        .chain(polygon[*j..].iter())
        .cloned()
        .collect();

    let loop2: Vec<Point> = polygon[(*i + 1)..=*j].to_vec();

    // Return the larger one
    let area1 = polygon_area(&loop1);
    let area2 = polygon_area(&loop2);

    if area1 >= area2 && loop1.len() >= 3 {
        loop1
    } else if loop2.len() >= 3 {
        loop2
    } else {
        polygon.to_vec()
    }
}

fn shrink_polygon(polygon: &[Point], amount: f32, anchor: Option<&Point>) -> Vec<Point> {
    if polygon.len() < 3 || amount <= 0.0 {
        return polygon.to_vec();
    }

    let centroid = polygon_centroid(polygon);
    let mut result = Vec::with_capacity(polygon.len());

    for p in polygon {
        let dx = p.x - centroid.x;
        let dy = p.y - centroid.y;
        let dist = (dx * dx + dy * dy).sqrt();

        if dist < 0.001 {
            result.push(p.clone());
            continue;
        }

        let mut shrink = amount;
        if let Some(anchor_pt) = anchor {
            let anchor_dist = p.distance_to(anchor_pt);
            let anchor_factor = (anchor_dist / 200.0).min(1.0);
            shrink *= anchor_factor;
        }

        let new_dist = (dist - shrink).max(dist * 0.1);
        let scale = new_dist / dist;

        result.push(Point::new(centroid.x + dx * scale, centroid.y + dy * scale));
    }

    if polygon_area(&result) < 100.0 {
        return polygon.to_vec();
    }

    result
}

fn find_closest_point_on_territory(point: &Point, territory: &[Point]) -> (Point, f32) {
    let (_, closest, dist) = find_closest_point_on_polygon(point, territory);
    (closest, dist)
}

fn merge_trail_with_polygon(trail: &[Point], polygon: &[Point]) -> Vec<Point> {
    if trail.len() < 2 || polygon.len() < 3 {
        return polygon.to_vec();
    }

    let trail_start = &trail[0];
    let trail_end = &trail[trail.len() - 1];

    let (start_idx, start_point, _) = find_closest_point_on_polygon(trail_start, polygon);
    let (end_idx, end_point, _) = find_closest_point_on_polygon(trail_end, polygon);

    let mut path1 = Vec::new();
    let mut path2 = Vec::new();

    path1.push(start_point.clone());
    let mut i = (start_idx + 1) % polygon.len();
    while i != (end_idx + 1) % polygon.len() {
        path1.push(polygon[i].clone());
        i = (i + 1) % polygon.len();
    }
    path1.push(end_point.clone());
    for p in trail.iter().rev() {
        path1.push(p.clone());
    }

    path2.push(start_point.clone());
    let mut i = start_idx;
    loop {
        path2.push(polygon[i].clone());
        if i == end_idx {
            break;
        }
        i = if i == 0 { polygon.len() - 1 } else { i - 1 };
    }
    path2.push(end_point.clone());
    for p in trail.iter().rev() {
        path2.push(p.clone());
    }

    let area1 = polygon_area(&path1);
    let area2 = polygon_area(&path2);

    if area1 > area2 { path1 } else { path2 }
}

fn polygon_contains_polygon(outer: &[Point], inner: &[Point]) -> bool {
    if inner.is_empty() || outer.len() < 3 {
        return false;
    }
    for p in inner {
        if !point_in_polygon(p, outer) {
            return false;
        }
    }
    true
}

fn subtract_polygon(base: &[Point], subtract: &[Point]) -> Option<Vec<Point>> {
    if base.len() < 3 || subtract.len() < 3 {
        return Some(base.to_vec());
    }

    let (base_min_x, base_max_x, base_min_y, base_max_y) = polygon_bounds(base);
    let (sub_min_x, sub_max_x, sub_min_y, sub_max_y) = polygon_bounds(subtract);

    // No overlap - bounding boxes don't intersect
    if base_max_x < sub_min_x
        || sub_max_x < base_min_x
        || base_max_y < sub_min_y
        || sub_max_y < base_min_y
    {
        return Some(base.to_vec());
    }

    // Check if subtract completely contains base
    if polygon_contains_polygon(subtract, base) {
        return None;
    }

    // Check actual overlap by sampling points
    let mut inside_count = 0;
    let mut outside_count = 0;
    for p in base.iter() {
        if point_in_polygon(p, subtract) {
            inside_count += 1;
        } else {
            outside_count += 1;
        }
    }

    // No overlap - no base points are inside subtract polygon
    if inside_count == 0 {
        // But check if subtract polygon intersects base edges
        let mut has_intersection = false;
        'outer: for i in 0..base.len() {
            let b1 = &base[i];
            let b2 = &base[(i + 1) % base.len()];
            for j in 0..subtract.len() {
                let s1 = &subtract[j];
                let s2 = &subtract[(j + 1) % subtract.len()];
                if line_intersection_with_t(b1, b2, s1, s2).is_some() {
                    has_intersection = true;
                    break 'outer;
                }
            }
        }
        if !has_intersection {
            return Some(base.to_vec());
        }
    }

    // All points inside - base is consumed
    if outside_count == 0 {
        return None;
    }

    // Use Sutherland-Hodgman-like approach: clip base against inverse of subtract
    // This keeps parts of base that are OUTSIDE subtract

    // Collect all points and intersections in order around the result polygon
    let mut result = Vec::new();
    let n_base = base.len();

    for i in 0..n_base {
        let curr = &base[i];
        let next = &base[(i + 1) % n_base];
        let curr_inside = point_in_polygon(curr, subtract);

        // Add current point if outside subtract
        if !curr_inside {
            result.push(curr.clone());
        }

        // Find intersections on this edge
        let mut edge_intersections: Vec<(Point, f32, usize)> = Vec::new();
        for j in 0..subtract.len() {
            let s1 = &subtract[j];
            let s2 = &subtract[(j + 1) % subtract.len()];
            if let Some((pt, t)) = line_intersection_with_t(curr, next, s1, s2) {
                edge_intersections.push((pt, t, j));
            }
        }

        // Sort by t parameter
        edge_intersections
            .sort_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal));

        // Process intersections
        for (pt, _, sub_edge) in &edge_intersections {
            result.push(pt.clone());

            // If we're entering subtract (going from outside to inside)
            // we need to walk the subtract polygon boundary that's inside base
            if !curr_inside || edge_intersections.len() > 1 {
                // Find the portion of subtract that's inside base
                // Walk from this intersection point along subtract boundary
                let mut sub_points_in_base: Vec<Point> = Vec::new();

                // Start walking from the next vertex after sub_edge
                let start_vertex = (*sub_edge + 1) % subtract.len();
                let mut j = start_vertex;
                let mut steps = 0;

                while steps < subtract.len() {
                    let sp = &subtract[j];
                    if point_in_polygon(sp, base) {
                        sub_points_in_base.push(sp.clone());
                    } else if !sub_points_in_base.is_empty() {
                        // We've exited base, stop collecting
                        break;
                    }
                    j = (j + 1) % subtract.len();
                    steps += 1;
                }

                // Add these points in reverse order (to maintain winding)
                for sp in sub_points_in_base.iter().rev() {
                    if result.is_empty() || sp.distance_to(result.last().unwrap()) > 2.0 {
                        result.push(sp.clone());
                    }
                }
            }
        }
    }

    // Clean up the result - remove duplicate/close points
    let mut cleaned = Vec::new();
    for p in &result {
        if cleaned.is_empty() || p.distance_to(cleaned.last().unwrap()) > 1.0 {
            cleaned.push(p.clone());
        }
    }

    // Close the polygon - remove last point if too close to first
    if cleaned.len() > 1
        && cleaned
            .first()
            .unwrap()
            .distance_to(cleaned.last().unwrap())
            < 1.0
    {
        cleaned.pop();
    }

    if cleaned.len() < 3 {
        // Polygon was mostly consumed
        let remaining_area = polygon_area(&cleaned);
        let original_area = polygon_area(base);

        if remaining_area < original_area * 0.1 {
            return None;
        }
        return Some(base.to_vec());
    }

    // Validate result has reasonable area
    let remaining_area = polygon_area(&cleaned);
    let original_area = polygon_area(base);

    if remaining_area > original_area * 1.1 {
        // Something went wrong, result is larger than original
        // Fall back to simple approach: just remove inside points
        let simple: Vec<Point> = base
            .iter()
            .filter(|p| !point_in_polygon(p, subtract))
            .cloned()
            .collect();
        if simple.len() >= 3 {
            return Some(simple);
        }
        return Some(base.to_vec());
    }

    Some(cleaned)
}

fn line_intersection_with_t(
    p1: &Point,
    p2: &Point,
    p3: &Point,
    p4: &Point,
) -> Option<(Point, f32)> {
    let d1x = p2.x - p1.x;
    let d1y = p2.y - p1.y;
    let d2x = p4.x - p3.x;
    let d2y = p4.y - p3.y;

    let cross = d1x * d2y - d1y * d2x;
    if cross.abs() < 0.0001 {
        return None;
    }

    let dx = p3.x - p1.x;
    let dy = p3.y - p1.y;

    let t = (dx * d2y - dy * d2x) / cross;
    let u = (dx * d1y - dy * d1x) / cross;

    if t >= 0.0 && t <= 1.0 && u >= 0.0 && u <= 1.0 {
        Some((Point::new(p1.x + t * d1x, p1.y + t * d1y), t))
    } else {
        None
    }
}

fn polygon_bounds(polygon: &[Point]) -> (f32, f32, f32, f32) {
    let mut min_x = f32::MAX;
    let mut max_x = f32::MIN;
    let mut min_y = f32::MAX;
    let mut max_y = f32::MIN;

    for p in polygon {
        min_x = min_x.min(p.x);
        max_x = max_x.max(p.x);
        min_y = min_y.min(p.y);
        max_y = max_y.max(p.y);
    }

    (min_x, max_x, min_y, max_y)
}

fn filter_wall_to_territory(wall: &[Point], territory: &[Point]) -> Vec<Point> {
    if wall.is_empty() || territory.len() < 3 {
        return Vec::new();
    }

    let mut result = Vec::new();
    let mut current_segment: Vec<Point> = Vec::new();

    for point in wall {
        if point_in_polygon(point, territory) {
            current_segment.push(point.clone());
        } else {
            if current_segment.len() >= 2 {
                if result.is_empty() {
                    result = current_segment.clone();
                } else if current_segment.len() > result.len() {
                    result = current_segment.clone();
                }
            }
            current_segment.clear();
        }
    }

    if current_segment.len() >= 2 && current_segment.len() > result.len() {
        result = current_segment;
    }

    result
}

// Simple hash for detecting changes in polygon data
fn hash_points(points: &[Point]) -> u64 {
    let mut hash: u64 = points.len() as u64;
    for (i, p) in points.iter().enumerate() {
        hash = hash.wrapping_mul(31).wrapping_add((p.x * 100.0) as u64);
        hash = hash.wrapping_mul(31).wrapping_add((p.y * 100.0) as u64);
        if i > 10 {
            break; // Sample first few points for performance
        }
    }
    hash
}

fn hash_walls(walls: &[Vec<Point>]) -> u64 {
    let mut hash: u64 = walls.len() as u64;
    for wall in walls {
        hash = hash.wrapping_mul(31).wrapping_add(hash_points(wall));
    }
    hash
}

#[derive(Debug, Clone, Serialize, Deserialize)]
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
    trail: Vec<Point>,
    alive: bool,
    is_boosting: bool,
    is_placing_wall: bool,
    current_wall: Vec<Point>,
    wall_budget: f32,
    walls: Vec<Vec<Point>>,
    territory_polygon: Vec<Point>,
    kills: u32,
    trail_start_point: Option<Point>,
}

impl Player {
    fn get_speed(&self) -> f32 {
        if self.is_boosting {
            PLAYER_SPEED * PLAYER_BOOST_MULTIPLIER
        } else {
            PLAYER_SPEED
        }
    }

    fn is_in_own_territory(&self, point: &Point) -> bool {
        point_in_polygon(point, &self.territory_polygon)
    }

    fn calculate_territory_area(&self) -> f32 {
        polygon_area(&self.territory_polygon)
    }

    fn near_own_territory(&self, point: &Point, distance: f32) -> bool {
        if self.territory_polygon.len() < 3 {
            return false;
        }
        for i in 0..self.territory_polygon.len() {
            let j = (i + 1) % self.territory_polygon.len();
            if point.distance_to_segment(&self.territory_polygon[i], &self.territory_polygon[j])
                < distance
            {
                return true;
            }
        }
        false
    }

    fn cleanup_walls_outside_territory(&mut self) {
        let mut new_walls = Vec::new();
        for wall in &self.walls {
            let filtered = filter_wall_to_territory(wall, &self.territory_polygon);
            if filtered.len() >= 2 {
                new_walls.push(filtered);
            }
        }
        self.walls = new_walls;
    }
}

impl Player {
    fn to_client_format(&self) -> ClientPlayer {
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
            trail: self.trail.clone(),
            alive: self.alive,
            is_boosting: self.is_boosting,
            is_placing_wall: self.is_placing_wall,
            current_wall: self.current_wall.clone(),
            wall_budget: self.wall_budget,
            walls: self.walls.clone(),
            territories: if self.territory_polygon.len() >= 3 {
                vec![self.territory_polygon.clone()]
            } else {
                vec![]
            },
            kills: self.kills,
            trail_start_point: self.trail_start_point.clone(),
        }
    }
}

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
    trail: Vec<Point>,
    alive: bool,
    is_boosting: bool,
    is_placing_wall: bool,
    current_wall: Vec<Point>,
    wall_budget: f32,
    walls: Vec<Vec<Point>>,
    territories: Vec<Vec<Point>>,
    kills: u32,
    trail_start_point: Option<Point>,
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
    trail: Option<Vec<Point>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    trail_start_point: Option<Option<Point>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    current_wall: Option<Vec<Point>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    walls: Option<Vec<Vec<Point>>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    territories: Option<Vec<Vec<Point>>>,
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
            hash_points(&player.territories[0])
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
            trail_hash: hash_points(&player.trail),
            trail_len: player.trail.len(),
            current_wall_hash: hash_points(&player.current_wall),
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
        let trail_hash = hash_points(&current.trail);
        if trail_hash != self.trail_hash || current.trail.len() != self.trail_len {
            delta.trail = Some(current.trail.clone());
            // Also send trail_start_point when trail changes
            delta.trail_start_point = Some(current.trail_start_point.clone());
        }

        // Current wall
        let current_wall_hash = hash_points(&current.current_wall);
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
            hash_points(&current.territories[0])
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

            let spawn_point = Point::new(x, y);
            let mut clear = true;

            for player in self.players.values() {
                let dist = spawn_point.distance_to(&Point::new(player.x, player.y));
                if dist < min_distance {
                    clear = false;
                    break;
                }
                if player.is_in_own_territory(&spawn_point) {
                    clear = false;
                    break;
                }
                let spawn_territory =
                    create_circle_polygon(&spawn_point, INITIAL_TERRITORY_RADIUS, 16);
                for p in &spawn_territory {
                    if player.is_in_own_territory(p) {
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

        let initial_territory =
            create_circle_polygon(&Point::new(x, y), INITIAL_TERRITORY_RADIUS, 48);
        let territory_area = polygon_area(&initial_territory);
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
            trail: Vec::new(),
            alive: true,
            is_boosting: false,
            is_placing_wall: false,
            current_wall: Vec::new(),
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
        let mut territory_captures: Vec<(String, Vec<Point>)> = Vec::new();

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

                let turn = angle_diff.max(-MAX_TURN_SPEED).min(MAX_TURN_SPEED);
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

            let old_pos = Point::new(old_x, old_y);
            let new_pos = Point::new(new_x, new_y);
            let mut hit_wall = false;
            let mut push_direction = (0.0f32, 0.0f32);

            for other_id in &player_ids {
                if let Some(other) = self.players.get(other_id) {
                    for wall in &other.walls {
                        for i in 0..wall.len().saturating_sub(1) {
                            if segments_intersect(&old_pos, &new_pos, &wall[i], &wall[i + 1]) {
                                hit_wall = true;
                                let wx = wall[i + 1].x - wall[i].x;
                                let wy = wall[i + 1].y - wall[i].y;
                                let len = (wx * wx + wy * wy).sqrt();
                                if len > 0.001 {
                                    let nx = -wy / len;
                                    let ny = wx / len;
                                    let to_old_x = old_x - wall[i].x;
                                    let to_old_y = old_y - wall[i].y;
                                    let side = to_old_x * nx + to_old_y * ny;
                                    if side > 0.0 {
                                        push_direction = (nx, ny);
                                    } else {
                                        push_direction = (-nx, -ny);
                                    }
                                }
                                break;
                            }
                            let dist = new_pos.distance_to_segment(&wall[i], &wall[i + 1]);
                            if dist < WALL_COLLISION_DISTANCE {
                                hit_wall = true;
                                let wx = wall[i + 1].x - wall[i].x;
                                let wy = wall[i + 1].y - wall[i].y;
                                let len = (wx * wx + wy * wy).sqrt();
                                if len > 0.001 {
                                    let nx = -wy / len;
                                    let ny = wx / len;
                                    let to_new_x = new_x - wall[i].x;
                                    let to_new_y = new_y - wall[i].y;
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

                let current_point = Point::new(player.x, player.y);
                let is_in_territory = player.is_in_own_territory(&current_point);
                let near_territory = player.near_own_territory(&current_point, 25.0);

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
                    let wall_cost = player
                        .current_wall
                        .last()
                        .map(|last| current_point.distance_to(last))
                        .unwrap_or(0.0);

                    if player.wall_budget >= wall_cost {
                        if player.current_wall.is_empty() || wall_cost > 10.0 {
                            player.current_wall.push(current_point.clone());
                            player.wall_budget -= wall_cost;
                        }
                    }
                } else if !player.is_placing_wall && !player.current_wall.is_empty() {
                    if player.current_wall.len() >= 2 {
                        player.walls.push(player.current_wall.clone());
                    }
                    player.current_wall.clear();
                }

                if is_in_territory && player.trail.is_empty() {
                    player.trail_start_point = None;
                } else if (is_in_territory || near_territory) && !player.trail.is_empty() {
                    if player.trail.len() > 3 {
                        let (end_point, _) = find_closest_point_on_territory(
                            &current_point,
                            &player.territory_polygon,
                        );

                        let mut trail = player.trail.clone();
                        trail.push(end_point);

                        if let Some(start_pt) = &player.trail_start_point {
                            trail.insert(0, start_pt.clone());
                        }

                        player.trail.clear();
                        player.trail_start_point = None;

                        let new_territory =
                            merge_trail_with_polygon(&trail, &player.territory_polygon);
                        territory_captures.push((id.clone(), new_territory));
                    } else {
                        player.trail.clear();
                        player.trail_start_point = None;
                    }
                } else if !is_in_territory {
                    if player.trail.is_empty() {
                        let (boundary_point, _) = find_closest_point_on_territory(
                            &Point::new(old_x, old_y),
                            &territory_clone,
                        );
                        player.trail_start_point = Some(boundary_point.clone());
                        player.trail.push(boundary_point);
                        player.trail.push(current_point);
                    } else if let Some(last) = player.trail.last() {
                        if current_point.distance_to(last) > TRAIL_POINT_DISTANCE {
                            player.trail.push(current_point);
                        }
                    }
                }
            }
        }

        let mut kills_by_capture: Vec<(String, String)> = Vec::new();

        for (capturer_id, new_territory) in territory_captures {
            if let Some(capturer) = self.players.get_mut(&capturer_id) {
                capturer.territory_polygon = new_territory.clone();

                let total_area = capturer.calculate_territory_area();
                let old_territory = capturer.territory;
                capturer.territory = (total_area / WORLD_AREA) * 100.0;

                if capturer.territory > old_territory {
                    let gained = capturer.territory - old_territory;
                    capturer.wall_budget += gained * WALL_PIXELS_PER_PERCENT;
                }

                println!(
                    "[DEBUG] '{}' captured! Now {:.2}%",
                    capturer.name, capturer.territory
                );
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

                    match subtract_polygon(&other.territory_polygon, &new_territory) {
                        None => {
                            kills_by_capture.push((capturer_id.clone(), other_id.clone()));
                            println!(
                                "[DEBUG] '{}' territory consumed by '{}'!",
                                other.name, capturer_name
                            );
                        }
                        Some(remaining) => {
                            if remaining.len() >= 3 {
                                // Extract only the component containing the player
                                let player_pos = Point::new(other.x, other.y);
                                let connected =
                                    extract_component_containing_point(&remaining, &player_pos);

                                // Check if player is still in valid territory
                                if connected.len() >= 3 && point_in_polygon(&player_pos, &connected)
                                {
                                    let old_area = other.calculate_territory_area();
                                    other.territory_polygon = connected;
                                    let new_area = other.calculate_territory_area();

                                    if (old_area - new_area).abs() > 0.1 {
                                        other.territory = (new_area / WORLD_AREA) * 100.0;
                                        other.cleanup_walls_outside_territory();
                                        println!(
                                            "[DEBUG] '{}' lost territory, now {:.2}%",
                                            other.name, other.territory
                                        );
                                    }
                                } else {
                                    // Player is not in any remaining territory - they're dead
                                    kills_by_capture.push((capturer_id.clone(), other_id.clone()));
                                    println!(
                                        "[DEBUG] '{}' lost all connected territory to '{}'!",
                                        other.name, capturer_name
                                    );
                                }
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
                format!("Territory consumed by {}!", killer_name),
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
            if let Some(player) = self.players.get(id) {
                if player.territory >= WIN_TERRITORY_PERCENT {
                    return (Some(id.clone()), deaths);
                }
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
                if !player.alive || player.trail.len() < MIN_TRAIL_LENGTH_FOR_COLLISION {
                    continue;
                }
                let current = Point::new(player.x, player.y);
                for i in 0..player.trail.len().saturating_sub(10) {
                    if current.distance_to(&player.trail[i]) < TRAIL_COLLISION_DISTANCE {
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
                let current = Point::new(hitter.x, hitter.y);

                for trail_owner_id in &player_ids {
                    if hitter_id == trail_owner_id {
                        continue;
                    }
                    if deaths.iter().any(|(d, _)| d == trail_owner_id) {
                        continue;
                    }

                    if let Some(trail_owner) = self.players.get(trail_owner_id) {
                        if !trail_owner.alive || trail_owner.trail.len() < 3 {
                            continue;
                        }

                        for tp in &trail_owner.trail {
                            if current.distance_to(tp) < TRAIL_COLLISION_DISTANCE {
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
            if let Ok(json) = serde_json::to_string(&msg) {
                if let Some(tx) = clients.read().await.get(&pid) {
                    let _ = tx.send(json);
                }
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

        let is_full_state = frame_count % FULL_STATE_INTERVAL == 0;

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
                            frame_count % DISTANT_PLAYER_UPDATE_INTERVAL == 0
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
                            trail_start_point: Some(player.trail_start_point.clone()),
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
