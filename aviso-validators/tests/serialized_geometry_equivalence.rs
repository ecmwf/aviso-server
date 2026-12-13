// (C) Copyright 2024- ECMWF and individual contributors.
//
// This software is licensed under the terms of the Apache Licence Version 2.0
// which can be obtained at http://www.apache.org/licenses/LICENSE-2.0.
// In applying this licence, ECMWF does not waive the privileges and immunities
// granted to it by virtue of its status as an intergovernmental organisation nor
// does it submit to any jurisdiction.

//! Serialized polygon and point-cloud parsing decodes plain arrays of number
//! pairs directly. These tests check that it gives exactly the results of the
//! general path, which parses a JSON value first: the same coordinates, bit
//! for bit, and the same errors.

use aviso_validators::{HARD_MAX_POINTS, PointCloudHandler, polygon::PolygonHandler};
use serde_json::Value;

/// Small deterministic generator, so failures are reproducible.
struct Lcg(u64);

impl Lcg {
    fn next(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        self.0 >> 33
    }

    fn pick<'a>(&mut self, items: &[&'a str]) -> &'a str {
        items[(self.next() as usize) % items.len()]
    }
}

/// Number spellings, including the ones whose decoding could differ:
/// integers, negative zero, exponents, out-of-range and overflowing values.
const NUMBERS: &[&str] = &[
    "0",
    "-0",
    "0.0",
    "-0.0",
    "1",
    "-1",
    "45",
    "45.5",
    "-45.123456789",
    "90",
    "-90",
    "90.0000001",
    "180",
    "-180",
    "180.5",
    "-181",
    "1e1",
    "1E1",
    "1e-7",
    "-2.5e+1",
    "4.5e1",
    "1e400",
    "-1e400",
    "1e-400",
    "123456789012345678901234567890",
    "18446744073709551616",
    "9007199254740993",
    "0.1",
    "0.30000000000000004",
    "13.400000000000000355",
];

/// Values that are not numbers, or not valid JSON at all.
const NON_NUMBERS: &[&str] = &[
    "\"1\"", "null", "true", "[]", "{}", "[1,2]", "NaN", "Infinity", "-", "01", "1.", ".5", "+1",
];

fn pair(rng: &mut Lcg) -> String {
    let component = |rng: &mut Lcg| {
        if rng.next().is_multiple_of(12) {
            rng.pick(NON_NUMBERS).to_string()
        } else {
            rng.pick(NUMBERS).to_string()
        }
    };
    match rng.next() % 20 {
        0 => format!("[{}]", component(rng)),
        1 => format!("[{},{},{}]", component(rng), component(rng), component(rng)),
        2 => "[]".to_string(),
        3 => rng.pick(NON_NUMBERS).to_string(),
        4 => format!("[ {} ,\n {} ]", component(rng), component(rng)),
        _ => format!("[{},{}]", component(rng), component(rng)),
    }
}

/// A serialized array of pairs, sometimes malformed around the array.
fn document(rng: &mut Lcg) -> String {
    let count = match rng.next() % 6 {
        0 => 0,
        1 => 1,
        2 => 4,
        _ => (rng.next() % 12) as usize,
    };
    let pairs: Vec<String> = (0..count).map(|_| pair(rng)).collect();
    let body = format!("[{}]", pairs.join(","));
    match rng.next() % 25 {
        0 => format!("{body}x"),
        1 => format!("{body},"),
        2 => body[..body.len() - 1].to_string(),
        3 => format!(" \t{body}\n "),
        4 => format!("[{body}]"),
        5 => "[".to_string(),
        6 => format!("{body}{body}"),
        _ => body,
    }
}

fn bits(coordinates: &[(f64, f64)]) -> Vec<(u64, u64)> {
    coordinates
        .iter()
        .map(|(lat, lon)| (lat.to_bits(), lon.to_bits()))
        .collect()
}

/// The polygon parser before the direct path: always through a JSON value.
fn polygon_reference(raw: &str) -> Result<Vec<(f64, f64)>, String> {
    let value: Value = serde_json::from_str(raw.trim())
        .map_err(|error| format!("invalid polygon JSON array: {error}"))?;
    PolygonHandler::parse_polygon_value(&value).map_err(|error| error.to_string())
}

fn assert_polygon_equivalent(raw: &str) {
    let actual = PolygonHandler::parse_polygon_coordinates(raw).map_err(|error| error.to_string());
    let expected = polygon_reference(raw);
    match (&actual, &expected) {
        (Ok(a), Ok(e)) => assert_eq!(bits(a), bits(e), "coordinates differ for {raw:?}"),
        (Err(a), Err(e)) => assert_eq!(a, e, "errors differ for {raw:?}"),
        _ => panic!("results differ for {raw:?}: {actual:?} vs {expected:?}"),
    }
}

/// The point-cloud parser before the direct path: through a JSON value.
fn point_cloud_reference(raw: &str, max_points: usize) -> Option<Result<Vec<(f64, f64)>, String>> {
    let value: Value = serde_json::from_str(raw).ok()?;
    Some(
        PointCloudHandler::parse_coordinates(&value, max_points, "point_cloud")
            .map_err(|error| error.to_string()),
    )
}

fn assert_point_cloud_equivalent(raw: &str, max_points: usize) {
    let actual = PointCloudHandler::parse_serialized_coordinates(raw, max_points, "point_cloud")
        .map_err(|error| error.to_string());
    match point_cloud_reference(raw, max_points) {
        None => assert_eq!(
            actual,
            Err("field 'point_cloud' point cloud is not valid JSON".to_string()),
            "invalid JSON must be reported as such for {raw:?}"
        ),
        Some(Ok(expected)) => match &actual {
            Ok(a) => assert_eq!(bits(a), bits(&expected), "coordinates differ for {raw:?}"),
            Err(error) => panic!("{raw:?}: expected {expected:?}, got error {error}"),
        },
        Some(Err(expected)) => assert_eq!(actual, Err(expected), "errors differ for {raw:?}"),
    }

    // Validation, including canonical JSON and the size limit, also agrees.
    if let Ok(value) = serde_json::from_str::<Value>(raw) {
        let actual = PointCloudHandler::validate_serialized(raw, max_points, "point_cloud")
            .map(|validated| validated.into_parts().1.to_string())
            .map_err(|error| error.to_string());
        let expected = PointCloudHandler::validate(&value, max_points, "point_cloud")
            .map(|validated| validated.into_parts().1.to_string())
            .map_err(|error| error.to_string());
        assert_eq!(actual, expected, "validation differs for {raw:?}");
    }
}

#[test]
fn generated_documents_parse_identically() {
    let mut rng = Lcg(0x5eed_a150);
    let mut accepted = 0;
    for _ in 0..50_000 {
        let raw = document(&mut rng);
        assert_polygon_equivalent(&raw);
        for max_points in [1, 4, HARD_MAX_POINTS] {
            assert_point_cloud_equivalent(&raw, max_points);
        }
        if PolygonHandler::parse_polygon_coordinates(&raw).is_ok() {
            accepted += 1;
        }
    }
    // The generator must exercise the accepting path, not only errors.
    assert!(accepted > 5_000, "only {accepted} documents parsed");
}

#[test]
fn edge_cases_parse_identically() {
    let cases = [
        "[]",
        "[[0,0]]",
        "[[-0,-0.0]]",
        "[[90,180],[-90,-180]]",
        "[[90.0000001,0]]",
        "[[0,180.0000001]]",
        "[[1e400,0]]",
        "[[1,2],[3]]",
        "[[1,2,3]]",
        "[[\"1\",2]]",
        "[[null,2]]",
        "[[1,2]] ",
        "  [[1,2]]",
        "[[1,2]]x",
        "[[1,2],]",
        "[[1,2]",
        "[{\"lat\":1,\"lon\":2}]",
        "[[52.5,13.4],[52.6,13.5],[52.5,13.6],[52.5,13.4]]",
        "[[18446744073709551616,1]]",
        "[[9007199254740993,1]]",
        "[[1,2]][[1,2]]",
    ];
    for raw in cases {
        assert_polygon_equivalent(raw);
        for max_points in [1, 3, HARD_MAX_POINTS] {
            assert_point_cloud_equivalent(raw, max_points);
        }
    }
}

#[test]
fn invalid_max_points_is_reported_before_the_points() {
    for raw in ["[[1,2]]", "[]", "[[91,0]]"] {
        for max_points in [0, HARD_MAX_POINTS + 1] {
            assert_point_cloud_equivalent(raw, max_points);
        }
    }
}

#[test]
fn largest_point_cloud_parses_identically() {
    let points: Vec<String> = (0..HARD_MAX_POINTS)
        .map(|i| {
            format!(
                "[{:.4},{:.4}]",
                (i % 180) as f64 - 89.5,
                (i % 360) as f64 - 179.5
            )
        })
        .collect();
    let raw = format!("[{}]", points.join(","));
    assert_point_cloud_equivalent(&raw, HARD_MAX_POINTS);
    let one_more = format!("[{},[0,0]]", points.join(","));
    assert_point_cloud_equivalent(&one_more, HARD_MAX_POINTS);
}
