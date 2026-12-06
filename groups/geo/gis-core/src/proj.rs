//! Map projections, WGS84 Vincenty geodesics, and slippy map tile math.

use std::f64::consts::PI;

pub const WGS84_A: f64 = 6_378_137.0;
pub const WGS84_F: f64 = 1.0 / 298.257_223_563;
pub const WGS84_B: f64 = WGS84_A * (1.0 - WGS84_F);
pub const WGS84_E2: f64 = WGS84_F * (2.0 - WGS84_F);
pub const MERCATOR_MAX_LAT: f64 = 85.051_128_779_806_59;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LonLat {
    pub lon_deg: f64,
    pub lat_deg: f64,
}

impl LonLat {
    pub const fn new(lon_deg: f64, lat_deg: f64) -> Self {
        Self { lon_deg, lat_deg }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MercatorPoint {
    pub x_m: f64,
    pub y_m: f64,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct UtmCoord {
    pub zone: u8,
    pub northern: bool,
    pub easting_m: f64,
    pub northing_m: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Crs {
    Wgs84,
    WebMercator,
    Utm { zone: u8, northern: bool },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TileCoord {
    pub z: u8,
    pub x: u32,
    pub y: u32,
}

pub fn wgs84_to_web_mercator(p: LonLat) -> MercatorPoint {
    let lat = p.lat_deg.clamp(-MERCATOR_MAX_LAT, MERCATOR_MAX_LAT).to_radians();
    let lon = p.lon_deg.to_radians();
    let x_m = WGS84_A * lon;
    let y_m = WGS84_A * ((PI * 0.25 + lat * 0.5).tan()).ln();
    MercatorPoint { x_m, y_m }
}

pub fn web_mercator_to_wgs84(m: MercatorPoint) -> LonLat {
    let lon_deg = (m.x_m / WGS84_A).to_degrees();
    let lat_rad = 2.0 * (m.y_m / WGS84_A).exp().atan() - PI * 0.5;
    LonLat::new(lon_deg, lat_rad.to_degrees())
}

pub fn utm_zone_for_lon(lon_deg: f64) -> u8 {
    let wrapped = ((lon_deg + 180.0).rem_euclid(360.0)) - 180.0;
    let z = ((wrapped + 180.0) / 6.0).floor() as i32 + 1;
    z.clamp(1, 60) as u8
}

/// Forward WGS84 -> UTM using Kruger series to 4th order (sub-millimeter accuracy).
pub fn wgs84_to_utm(p: LonLat) -> UtmCoord {
    let zone = utm_zone_for_lon(p.lon_deg);
    wgs84_to_utm_in_zone(p, zone, p.lat_deg >= 0.0)
}

pub fn wgs84_to_utm_in_zone(p: LonLat, zone: u8, northern: bool) -> UtmCoord {
    let k0 = 0.9996_f64;
    let n = WGS84_F / (2.0 - WGS84_F);
    let n2 = n * n;
    let n3 = n2 * n;
    let n4 = n3 * n;

    let a_bar = (WGS84_A / (1.0 + n)) * (1.0 + n2 * 0.25 + n4 / 64.0);
    let alpha = [
        0.5 * n - (2.0 / 3.0) * n2 + (5.0 / 16.0) * n3 + (41.0 / 180.0) * n4,
        (13.0 / 48.0) * n2 - (3.0 / 5.0) * n3 + (557.0 / 1440.0) * n4,
        (61.0 / 240.0) * n3 - (103.0 / 140.0) * n4,
        (49_561.0 / 161_280.0) * n4,
    ];

    let phi = p.lat_deg.to_radians();
    let lon0_deg = (f64::from(zone) - 1.0) * 6.0 - 180.0 + 3.0;
    let dlam = (p.lon_deg - lon0_deg).to_radians();

    let s = (2.0 * n.sqrt()) / (1.0 + n);
    let t = (phi.sin().atanh() - s * (s * phi.sin()).atanh()).sinh();
    let xi_p = t.atan2(dlam.cos());
    let eta_p = (dlam.sin() / (t * t + dlam.cos() * dlam.cos()).sqrt()).asinh();

    let mut xi = xi_p;
    let mut eta = eta_p;
    for (idx, &a_j) in alpha.iter().enumerate() {
        let j = (idx + 1) as f64;
        let k = 2.0 * j;
        xi += a_j * (k * xi_p).sin() * (k * eta_p).cosh();
        eta += a_j * (k * xi_p).cos() * (k * eta_p).sinh();
    }

    let easting_m = 500_000.0 + k0 * a_bar * eta;
    let false_northing = if northern { 0.0 } else { 10_000_000.0 };
    let northing_m = false_northing + k0 * a_bar * xi;

    UtmCoord {
        zone,
        northern,
        easting_m,
        northing_m,
    }
}

pub fn utm_to_wgs84(u: UtmCoord) -> LonLat {
    let k0 = 0.9996_f64;
    let n = WGS84_F / (2.0 - WGS84_F);
    let n2 = n * n;
    let n3 = n2 * n;
    let n4 = n3 * n;

    let a_bar = (WGS84_A / (1.0 + n)) * (1.0 + n2 * 0.25 + n4 / 64.0);
    let beta = [
        0.5 * n - (2.0 / 3.0) * n2 + (37.0 / 96.0) * n3 - (1.0 / 360.0) * n4,
        (1.0 / 48.0) * n2 + (1.0 / 15.0) * n3 - (437.0 / 1440.0) * n4,
        (17.0 / 480.0) * n3 - (37.0 / 840.0) * n4,
        (4397.0 / 161_280.0) * n4,
    ];
    let delta = [
        2.0 * n - (2.0 / 3.0) * n2 - 2.0 * n3 + (116.0 / 45.0) * n4,
        (7.0 / 3.0) * n2 - (8.0 / 5.0) * n3 - (227.0 / 45.0) * n4,
        (56.0 / 15.0) * n3 - (136.0 / 35.0) * n4,
        (4279.0 / 630.0) * n4,
    ];

    let false_northing = if u.northern { 0.0 } else { 10_000_000.0 };
    let xi = (u.northing_m - false_northing) / (k0 * a_bar);
    let eta = (u.easting_m - 500_000.0) / (k0 * a_bar);

    let mut xi_p = xi;
    let mut eta_p = eta;
    for (idx, &b_j) in beta.iter().enumerate() {
        let j = (idx + 1) as f64;
        let k = 2.0 * j;
        xi_p -= b_j * (k * xi).sin() * (k * eta).cosh();
        eta_p -= b_j * (k * xi).cos() * (k * eta).sinh();
    }

    let chi = (xi_p.sin() / eta_p.cosh()).asin();
    let mut phi = chi;
    for (idx, &d_j) in delta.iter().enumerate() {
        let j = (idx + 1) as f64;
        phi += d_j * (2.0 * j * chi).sin();
    }

    let lon0_deg = (f64::from(u.zone) - 1.0) * 6.0 - 180.0 + 3.0;
    let dlam = eta_p.sinh().atan2(xi_p.cos());

    LonLat::new(lon0_deg + dlam.to_degrees(), phi.to_degrees())
}

pub fn reproject_point(x: f64, y: f64, from: Crs, to: Crs) -> (f64, f64) {
    if from == to {
        return (x, y);
    }
    let wgs = match from {
        Crs::Wgs84 => LonLat::new(x, y),
        Crs::WebMercator => web_mercator_to_wgs84(MercatorPoint { x_m: x, y_m: y }),
        Crs::Utm { zone, northern } => utm_to_wgs84(UtmCoord {
            zone,
            northern,
            easting_m: x,
            northing_m: y,
        }),
    };
    match to {
        Crs::Wgs84 => (wgs.lon_deg, wgs.lat_deg),
        Crs::WebMercator => {
            let m = wgs84_to_web_mercator(wgs);
            (m.x_m, m.y_m)
        }
        Crs::Utm { zone, northern } => {
            let u = wgs84_to_utm_in_zone(wgs, zone, northern);
            (u.easting_m, u.northing_m)
        }
    }
}

/// Vincenty inverse geodesic distance on the WGS84 ellipsoid (meters).
pub fn vincenty_distance_m(a: LonLat, b: LonLat) -> f64 {
    if (a.lon_deg - b.lon_deg).abs() < 1e-13 && (a.lat_deg - b.lat_deg).abs() < 1e-13 {
        return 0.0;
    }

    let phi1 = a.lat_deg.to_radians();
    let phi2 = b.lat_deg.to_radians();
    let l = (b.lon_deg - a.lon_deg).to_radians();

    let u1 = ((1.0 - WGS84_F) * phi1.tan()).atan();
    let u2 = ((1.0 - WGS84_F) * phi2.tan()).atan();
    let (sin_u1, cos_u1) = u1.sin_cos();
    let (sin_u2, cos_u2) = u2.sin_cos();

    let mut lambda = l;
    let mut cos_sq_alpha = 0.0;
    let mut sin_sigma = 0.0;
    let mut cos_sigma = 0.0;
    let mut cos_2sigma_m = 0.0;
    let mut sigma = 0.0;

    let mut converged = false;
    for _ in 0..200 {
        let (sin_lam, cos_lam) = lambda.sin_cos();
        let t1 = cos_u2 * sin_lam;
        let t2 = cos_u1 * sin_u2 - sin_u1 * cos_u2 * cos_lam;
        sin_sigma = (t1 * t1 + t2 * t2).sqrt();
        if sin_sigma == 0.0 {
            return 0.0;
        }
        cos_sigma = sin_u1 * sin_u2 + cos_u1 * cos_u2 * cos_lam;
        sigma = sin_sigma.atan2(cos_sigma);
        let sin_alpha = cos_u1 * cos_u2 * sin_lam / sin_sigma;
        cos_sq_alpha = 1.0 - sin_alpha * sin_alpha;
        cos_2sigma_m = if cos_sq_alpha != 0.0 {
            cos_sigma - 2.0 * sin_u1 * sin_u2 / cos_sq_alpha
        } else {
            0.0
        };
        let c = (WGS84_F / 16.0) * cos_sq_alpha * (4.0 + WGS84_F * (4.0 - 3.0 * cos_sq_alpha));
        let prev = lambda;
        lambda = l
            + (1.0 - c)
                * WGS84_F
                * sin_alpha
                * (sigma
                    + c * sin_sigma
                        * (cos_2sigma_m + c * cos_sigma * (-1.0 + 2.0 * cos_2sigma_m * cos_2sigma_m)));
        if (lambda - prev).abs() < 1e-12 {
            converged = true;
            break;
        }
    }

    if !converged {
        return haversine_distance_m(a, b);
    }

    let u_sq = cos_sq_alpha * (WGS84_A * WGS84_A - WGS84_B * WGS84_B) / (WGS84_B * WGS84_B);
    let cap_a = 1.0 + (u_sq / 16_384.0) * (4096.0 + u_sq * (-768.0 + u_sq * (320.0 - 175.0 * u_sq)));
    let cap_b = (u_sq / 1024.0) * (256.0 + u_sq * (-128.0 + u_sq * (74.0 - 47.0 * u_sq)));
    let delta_sigma = cap_b
        * sin_sigma
        * (cos_2sigma_m
            + (cap_b * 0.25)
                * (cos_sigma * (-1.0 + 2.0 * cos_2sigma_m * cos_2sigma_m)
                    - (cap_b / 6.0)
                        * cos_2sigma_m
                        * (-3.0 + 4.0 * sin_sigma * sin_sigma)
                        * (-3.0 + 4.0 * cos_2sigma_m * cos_2sigma_m)));

    WGS84_B * cap_a * (sigma - delta_sigma)
}

pub fn haversine_distance_m(a: LonLat, b: LonLat) -> f64 {
    const MEAN_EARTH_RADIUS_M: f64 = 6_371_008.8;
    let dlat = (b.lat_deg - a.lat_deg).to_radians();
    let dlon = (b.lon_deg - a.lon_deg).to_radians();
    let lat1 = a.lat_deg.to_radians();
    let lat2 = b.lat_deg.to_radians();
    let s1 = (dlat * 0.5).sin();
    let s2 = (dlon * 0.5).sin();
    let h = s1 * s1 + lat1.cos() * lat2.cos() * s2 * s2;
    2.0 * MEAN_EARTH_RADIUS_M * h.clamp(0.0, 1.0).sqrt().asin()
}

pub fn lonlat_to_tile(p: LonLat, z: u8) -> TileCoord {
    let n = (1_u64 << z) as f64;
    let max_idx = (1_u32 << z).saturating_sub(1);
    let x = (((p.lon_deg + 180.0) / 360.0) * n).floor().clamp(0.0, f64::from(max_idx)) as u32;
    let lat_rad = p.lat_deg.clamp(-MERCATOR_MAX_LAT, MERCATOR_MAX_LAT).to_radians();
    let merc_y = ((lat_rad.tan() + 1.0 / lat_rad.cos()).ln()) / PI;
    let y = ((1.0 - merc_y) * 0.5 * n).floor().clamp(0.0, f64::from(max_idx)) as u32;
    TileCoord { z, x, y }
}

/// Returns `(south_west, north_east)` bounds in WGS84.
pub fn tile_bounds_wgs84(t: TileCoord) -> (LonLat, LonLat) {
    let n = (1_u64 << t.z) as f64;
    let lon_w = f64::from(t.x) / n * 360.0 - 180.0;
    let lon_e = f64::from(t.x + 1) / n * 360.0 - 180.0;
    let lat_n = (PI * (1.0 - 2.0 * f64::from(t.y) / n)).sinh().atan().to_degrees();
    let lat_s = (PI * (1.0 - 2.0 * f64::from(t.y + 1) / n)).sinh().atan().to_degrees();
    (LonLat::new(lon_w, lat_s), LonLat::new(lon_e, lat_n))
}
