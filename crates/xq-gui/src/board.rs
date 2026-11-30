//! 棋盘纯几何：交叉点与屏幕坐标的相互映射，不依赖窗口。

use egui::{Pos2, Rect};
use xq_core::Square;

/// 棋盘网格几何。
///
/// 约定：`file` 0..=8 从左到右，`rank` 9 在最上方，`rank` 0 在最下方；
/// 网格包含 9 条竖线与 10 条横线，共 90 个交叉点。
#[derive(Clone, Copy, Debug)]
pub struct BoardGeometry {
    rect: Rect,
    cell_w: f32,
    cell_h: f32,
    flipped: bool,
}

impl BoardGeometry {
    /// 以网格外接矩形创建几何。
    #[must_use]
    pub fn new(rect: Rect) -> Self {
        Self::new_flipped(rect, false)
    }

    /// 以网格外接矩形创建几何，可选择 180° 翻转视角。
    #[must_use]
    pub fn new_flipped(rect: Rect, flipped: bool) -> Self {
        Self {
            rect,
            cell_w: rect.width() / 8.0,
            cell_h: rect.height() / 9.0,
            flipped,
        }
    }

    /// 网格外接矩形。
    #[must_use]
    pub fn rect(&self) -> Rect {
        self.rect
    }

    /// 单个格子的尺寸。
    #[must_use]
    pub fn cell_size(&self) -> egui::Vec2 {
        egui::vec2(self.cell_w, self.cell_h)
    }

    /// 交叉点的屏幕坐标。
    #[must_use]
    pub fn square_center(&self, square: Square) -> Pos2 {
        let file = if self.flipped {
            8 - square.file
        } else {
            square.file
        };
        let row = if self.flipped {
            square.rank
        } else {
            9 - square.rank
        };
        Pos2::new(
            self.rect.left() + f32::from(file) * self.cell_w,
            self.rect.top() + f32::from(row) * self.cell_h,
        )
    }

    /// 屏幕坐标对应的最近交叉点；落在网格外时返回 `None`。
    #[must_use]
    pub fn hit_test(&self, pos: Pos2) -> Option<Square> {
        if self.cell_w <= 0.0 || self.cell_h <= 0.0 || !self.rect.contains(pos) {
            return None;
        }
        let file = ((pos.x - self.rect.left()) / self.cell_w).round() as i32;
        let row = ((pos.y - self.rect.top()) / self.cell_h).round() as i32;
        let file = file.clamp(0, 8) as u8;
        let row = row.clamp(0, 9) as u8;
        if self.flipped {
            Some(Square {
                file: 8 - file,
                rank: row,
            })
        } else {
            Some(Square {
                file,
                rank: 9 - row,
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::pos2;

    fn geometry() -> BoardGeometry {
        BoardGeometry::new(Rect::from_min_size(
            pos2(10.0, 20.0),
            egui::vec2(80.0, 90.0),
        ))
    }

    fn square(file: u8, rank: u8) -> Square {
        Square::new(file, rank).expect("测试坐标合法")
    }

    fn assert_pos_close(actual: Pos2, expected: Pos2) {
        assert!((actual.x - expected.x).abs() < 0.01, "x 不匹配");
        assert!((actual.y - expected.y).abs() < 0.01, "y 不匹配");
    }

    #[test]
    fn all_intersections_roundtrip_through_hit_test() {
        let geometry = geometry();
        for rank in 0..10u8 {
            for file in 0..9u8 {
                let square = square(file, rank);
                let center = geometry.square_center(square);
                assert_eq!(geometry.hit_test(center), Some(square));
            }
        }
    }

    #[test]
    fn points_outside_grid_return_none() {
        let geometry = geometry();
        for pos in [
            pos2(9.9, 20.0),
            pos2(90.1, 20.0),
            pos2(10.0, 19.9),
            pos2(10.0, 110.1),
            pos2(0.0, 0.0),
            pos2(100.0, 200.0),
        ] {
            assert_eq!(geometry.hit_test(pos), None, "{pos:?} 在网格外");
        }
    }

    #[test]
    fn corner_coordinates_are_correct() {
        let geometry = geometry();
        assert_pos_close(geometry.square_center(square(0, 9)), pos2(10.0, 20.0));
        assert_pos_close(geometry.square_center(square(8, 9)), pos2(90.0, 20.0));
        assert_pos_close(geometry.square_center(square(0, 0)), pos2(10.0, 110.0));
        assert_pos_close(geometry.square_center(square(8, 0)), pos2(90.0, 110.0));
    }

    #[test]
    fn file_increases_left_to_right_and_rank_top_to_bottom() {
        let geometry = geometry();
        let a9 = geometry.square_center(square(0, 9));
        let i9 = geometry.square_center(square(8, 9));
        let a0 = geometry.square_center(square(0, 0));
        assert!(a9.x < i9.x);
        assert!(a9.y < a0.y);
    }

    #[test]
    fn flipped_geometry_roundtrips_and_mirrors_corners() {
        let rect = Rect::from_min_size(pos2(10.0, 20.0), egui::vec2(80.0, 90.0));
        let geometry = BoardGeometry::new_flipped(rect, true);
        for rank in 0..10u8 {
            for file in 0..9u8 {
                let square = square(file, rank);
                let center = geometry.square_center(square);
                assert_eq!(geometry.hit_test(center), Some(square));
            }
        }
        assert_pos_close(geometry.square_center(square(0, 9)), pos2(90.0, 110.0));
        assert_pos_close(geometry.square_center(square(8, 0)), pos2(10.0, 20.0));
    }

    #[test]
    fn zero_sized_geometry_does_not_panic() {
        let geometry =
            BoardGeometry::new(Rect::from_min_size(pos2(0.0, 0.0), egui::vec2(0.0, 0.0)));
        assert_eq!(geometry.hit_test(pos2(0.0, 0.0)), None);
    }
}
