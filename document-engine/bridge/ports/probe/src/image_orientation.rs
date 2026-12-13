/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::io::Cursor;

use image::ImageDecoder;
use image::codecs::jpeg::JpegDecoder;
use image::metadata::Orientation;

/// Read retained JPEG metadata using the same missing/invalid EXIF fallback as Servo.
/// This only reads headers; it does not decode or rewrite the encoded image.
pub fn jpeg_orientation(bytes: &[u8]) -> Result<Orientation, String> {
    let mut decoder = JpegDecoder::new(Cursor::new(bytes)).map_err(|error| error.to_string())?;
    decoder.orientation().map_err(|error| error.to_string())
}

/// Map raw normalized image coordinates into the visually oriented unit square.
/// The coefficients use x' = a*x + c*y + e, y' = b*x + d*y + f.
pub fn normalized_transform(orientation: Orientation) -> [f32; 6] {
    match orientation {
        Orientation::NoTransforms => [1., 0., 0., 1., 0., 0.],
        Orientation::FlipHorizontal => [-1., 0., 0., 1., 1., 0.],
        Orientation::Rotate180 => [-1., 0., 0., -1., 1., 1.],
        Orientation::FlipVertical => [1., 0., 0., -1., 0., 1.],
        Orientation::Rotate90FlipH => [0., 1., 1., 0., 0., 0.],
        Orientation::Rotate90 => [0., 1., -1., 0., 1., 0.],
        Orientation::Rotate270FlipH => [0., -1., -1., 0., 1., 1.],
        Orientation::Rotate270 => [0., -1., 1., 0., 0., 1.],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_exif_orientations_place_independent_corner_labels() {
        // Expected destination corners for raw TL, TR, BR, BL, from EXIF's
        // eight explicit visual arrangements rather than the matrix formula.
        let corners = [[0., 0.], [1., 0.], [1., 1.], [0., 1.]];
        let expected = [
            [0, 1, 2, 3],
            [1, 0, 3, 2],
            [2, 3, 0, 1],
            [3, 2, 1, 0],
            [0, 3, 2, 1],
            [1, 2, 3, 0],
            [2, 1, 0, 3],
            [3, 0, 1, 2],
        ];
        for exif in 1..=8 {
            let [a, b, c, d, e, f] = normalized_transform(Orientation::from_exif(exif).unwrap());
            for (source, [x, y]) in corners.iter().copied().enumerate() {
                assert_eq!(
                    [a * x + c * y + e, b * x + d * y + f],
                    corners[expected[usize::from(exif - 1)][source]],
                    "EXIF {exif}, corner {source}"
                );
            }
        }
    }
}
