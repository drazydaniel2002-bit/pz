//! The streets of a map (`streets.xml`): their names and the line each
//! follows, and where along it a name fits.

use quick_xml::events::Event;
use quick_xml::Reader;

/// A street: its middle line in squares, how wide it is.
#[derive(Clone, Debug, PartialEq)]
pub struct Street {
    pub name: String,
    pub width: f32,
    pub points: Vec<(f32, f32)>,
    /// The box around the points: least x and y, most x and y.
    pub bounds: [f32; 4],
}

impl Street {
    fn new(name: String, width: f32, points: Vec<(f32, f32)>) -> Self {
        let mut b = [f32::MAX, f32::MAX, f32::MIN, f32::MIN];
        for &(x, y) in &points {
            b = [b[0].min(x), b[1].min(y), b[2].max(x), b[3].max(y)];
        }
        Street { name, width, points, bounds: b }
    }

    /// Some of it may be within `view` (least x and y, most x and y).
    pub fn may_show(&self, view: [f32; 4]) -> bool {
        let b = self.bounds;
        b[0] <= view[2] && b[2] >= view[0] && b[1] <= view[3] && b[3] >= view[1]
    }
}

/// Reads a `streets.xml`.
pub fn read(xml: &str) -> Result<Vec<Street>, quick_xml::Error> {
    let mut reader = Reader::from_str(xml);
    let mut streets = Vec::new();
    let mut open: Option<(String, f32, Vec<(f32, f32)>)> = None;
    loop {
        match reader.read_event()? {
            Event::Start(e) | Event::Empty(e) => {
                let attr = |name: &str| {
                    e.attributes()
                        .flatten()
                        .find(|a| a.key.as_ref() == name.as_bytes())
                        .and_then(|a| a.normalized_value(quick_xml::XmlVersion::Implicit1_0).ok().map(|v| v.into_owned()))
                };
                let number = |name: &str| attr(name).and_then(|v| v.trim().parse::<f32>().ok());
                match e.name().as_ref() {
                    b"street" => {
                        open = Some((attr("name").unwrap_or_default(), number("width").unwrap_or(5.0), Vec::new()));
                    }
                    b"point" => {
                        if let (Some((_, _, points)), Some(x), Some(y)) = (open.as_mut(), number("x"), number("y")) {
                            points.push((x, y));
                        }
                    }
                    _ => {}
                }
            }
            Event::End(e) if e.name().as_ref() == b"street" => {
                if let Some((name, width, points)) = open.take().filter(|s| s.2.len() > 1 && !s.0.is_empty()) {
                    streets.push(Street::new(name, width, points));
                }
            }
            Event::Eof => return Ok(streets),
            _ => {}
        }
    }
}

/// Where a name goes on the screen: its middle and the direction it reads
/// in (of length 1, never upside down).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct NamePlace {
    pub x: f32,
    pub y: f32,
    pub along: (f32, f32),
}

/// The places for a name `long` pixels long on a street drawn through
/// `line`: on each straight stretch it fits in, again every `every` pixels.
pub fn name_places(line: &[(f32, f32)], long: f32, every: f32) -> Vec<NamePlace> {
    let mut places = Vec::new();
    for w in line.windows(2) {
        let (a, b) = (w[0], w[1]);
        let (dx, dy) = (b.0 - a.0, b.1 - a.1);
        let len = dx.hypot(dy);
        if len < long * 1.1 || len <= 0.0 {
            continue;
        }
        let mut along = (dx / len, dy / len);
        if along.0 < -1.0e-3 || along.0.abs() <= 1.0e-3 && along.1 > 0.0 {
            along = (-along.0, -along.1);
        }
        let n = (len / every.max(long * 2.0)).floor().max(1.0);
        for i in 0..n as i32 {
            let t = (i as f32 + 0.5) / n;
            places.push(NamePlace { x: a.0 + dx * t, y: a.1 + dy * t, along });
        }
    }
    places
}

#[cfg(test)]
mod tests {
    use super::*;

    const TWO: &str = r#"<streets version="1">
        <street name="Oak &amp; Elm" width="8"><points><point x="10" y="20"/><point x="110.5" y="20"/></points></street>
        <street name="Dot" width="5"><points><point x="1" y="1"/></points></street>
        <street name="Main St"><points><point x="0" y="50"/><point x="0" y="0"/></points></street>
    </streets>"#;

    #[test]
    fn reads_the_streets_with_a_line() {
        let s = read(TWO).unwrap();
        assert_eq!(s.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), ["Oak & Elm", "Main St"]);
        assert_eq!(s[0].width, 8.0);
        assert_eq!(s[0].bounds, [10.0, 20.0, 110.5, 20.0]);
        assert!(s[0].may_show([100.0, 0.0, 200.0, 40.0]) && !s[0].may_show([111.0, 0.0, 200.0, 40.0]));
    }

    #[test]
    fn names_go_where_they_fit_and_read_left_to_right_or_upwards() {
        assert!(name_places(&[(0.0, 0.0), (30.0, 0.0)], 40.0, 300.0).is_empty());
        let back = name_places(&[(100.0, 0.0), (0.0, 0.0)], 40.0, 300.0);
        assert_eq!(back, [NamePlace { x: 50.0, y: 0.0, along: (1.0, 0.0) }]);
        let down = name_places(&[(0.0, 0.0), (0.0, 100.0)], 40.0, 300.0);
        assert_eq!(down[0].along, (0.0, -1.0));
        assert_eq!(name_places(&[(0.0, 0.0), (900.0, 0.0)], 40.0, 300.0).len(), 3);
    }
}
