//! Раскладка treemap («квадратичная», Bruls и др.): прямоугольник делится между
//! элементами пропорционально размеру, а клетки стараются быть ближе к квадрату.
//! Вложенная раскладка дерева: у папки — полоска заголовка, внутри — её содержимое.

use crate::diskmap::Tree;

/// Прямоугольник: x, y, ширина, высота.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    pub fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self { x, y, w, h }
    }

    pub fn area(&self) -> f32 {
        self.w * self.h
    }

    pub fn contains(&self, px: f32, py: f32) -> bool {
        px >= self.x && py >= self.y && px < self.x + self.w && py < self.y + self.h
    }

    fn shrink(&self, d: f32) -> Rect {
        Rect::new(
            self.x + d,
            self.y + d,
            (self.w - 2.0 * d).max(0.0),
            (self.h - 2.0 * d).max(0.0),
        )
    }
}

/// Разложить размеры (крупные первыми) по прямоугольнику. Нулевые получают пустую клетку.
pub fn squarify(sizes: &[u64], r: Rect) -> Vec<Rect> {
    let mut out = vec![Rect::new(r.x, r.y, 0.0, 0.0); sizes.len()];
    let total: f64 = sizes.iter().map(|&s| s as f64).sum();
    if total <= 0.0 || r.w <= 0.0 || r.h <= 0.0 {
        return out;
    }
    let scale = (r.w as f64 * r.h as f64) / total;
    let areas: Vec<f64> = sizes.iter().map(|&s| s as f64 * scale).collect();
    let (mut x, mut y, mut w, mut h) = (r.x as f64, r.y as f64, r.w as f64, r.h as f64);
    let mut i = 0;
    let n = areas.iter().rposition(|&a| a > 0.0).map_or(0, |p| p + 1);
    while i < n {
        let side = w.min(h);
        // Набираем строку, пока худшее соотношение сторон улучшается.
        let mut j = i + 1;
        let mut sum = areas[i];
        let mut worst = worst_ratio(areas[i], areas[i], sum, side);
        while j < n {
            let s2 = sum + areas[j];
            let w2 = worst_ratio(areas[i], areas[j], s2, side);
            if w2 > worst {
                break;
            }
            worst = w2;
            sum = s2;
            j += 1;
        }
        // Уложить строку вдоль короткой стороны.
        if w >= h {
            let cw = if h > 0.0 { sum / h } else { 0.0 };
            let mut cy = y;
            for k in i..j {
                let ch = if cw > 0.0 { areas[k] / cw } else { 0.0 };
                out[k] = Rect::new(x as f32, cy as f32, cw as f32, ch as f32);
                cy += ch;
            }
            x += cw;
            w -= cw;
        } else {
            let ch = if w > 0.0 { sum / w } else { 0.0 };
            let mut cx = x;
            for k in i..j {
                let cw = if ch > 0.0 { areas[k] / ch } else { 0.0 };
                out[k] = Rect::new(cx as f32, y as f32, cw as f32, ch as f32);
                cx += cw;
            }
            y += ch;
            h -= ch;
        }
        i = j;
    }
    out
}

/// Худшее соотношение сторон в строке: самый крупный `big`, самый мелкий `small`.
fn worst_ratio(big: f64, small: f64, sum: f64, side: f64) -> f64 {
    let s2 = sum * sum;
    let w2 = side * side;
    (w2 * big / s2).max(s2 / (w2 * small.max(f64::MIN_POSITIVE)))
}

/// Клетка карты.
#[derive(Clone, Copy, Debug)]
pub struct Cell {
    pub id: u32,
    pub rect: Rect,
    pub depth: u16,
    /// Папка, содержимое которой нарисовано внутри (у неё есть полоска заголовка).
    pub open: bool,
}

/// Высота полоски заголовка папки.
pub const HEADER: f32 = 16.0;
/// Мельче этого (по площади, в точках) папку не раскрываем.
const MIN_OPEN_AREA: f32 = 900.0;
/// Мельче этого клетку не рисуем совсем.
const MIN_CELL_AREA: f32 = 2.0;
/// Предел клеток: сверх него карта всё равно не читается, а кадр тормозит.
pub const MAX_CELLS: usize = 40_000;

/// Вложенная раскладка поддерева `root` в прямоугольник. Порядок — сверху вниз:
/// папка раньше своего содержимого (удобно рисовать и искать «самую глубокую» клетку).
pub fn layout(tree: &Tree, root: u32, r: Rect) -> Vec<Cell> {
    let mut out = Vec::new();
    let mut stack = vec![(root, r, 0u16)];
    while let Some((id, rect, depth)) = stack.pop() {
        if out.len() >= MAX_CELLS {
            break;
        }
        if rect.area() < MIN_CELL_AREA {
            continue;
        }
        let can_open = tree.is_dir(id)
            && tree.has_children(id)
            && rect.area() >= MIN_OPEN_AREA
            && rect.w > 24.0
            && rect.h > HEADER + 8.0;
        out.push(Cell {
            id,
            rect,
            depth,
            open: can_open,
        });
        if !can_open {
            continue;
        }
        let inner = Rect::new(rect.x, rect.y + HEADER, rect.w, rect.h - HEADER).shrink(2.0);
        let kids: Vec<u32> = tree.children(id).filter(|&c| tree.size(c) > 0).collect();
        let sizes: Vec<u64> = kids.iter().map(|&c| tree.size(c)).collect();
        let rects = squarify(&sizes, inner);
        // В стек в обратном порядке: крупные раскладываются первыми.
        for (k, cr) in kids.iter().zip(rects).rev() {
            stack.push((*k, cr.shrink(0.5), depth + 1));
        }
    }
    out
}

/// Самая глубокая клетка под точкой.
pub fn hit(cells: &[Cell], x: f32, y: f32) -> Option<usize> {
    cells.iter().rposition(|c| c.rect.contains(x, y))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn total_area(v: &[Rect]) -> f32 {
        v.iter().map(Rect::area).sum()
    }

    #[test]
    fn fills_rect_proportionally() {
        let sizes = [600, 300, 60, 30, 10];
        let r = Rect::new(10.0, 20.0, 400.0, 250.0);
        let out = squarify(&sizes, r);
        assert!((total_area(&out) - r.area()).abs() < 1.0);
        for (s, c) in sizes.iter().zip(&out) {
            let want = *s as f32 / 1000.0 * r.area();
            assert!((c.area() - want).abs() < 1.0, "{s}: {} против {want}", c.area());
            // Внутри исходного прямоугольника.
            assert!(c.x >= r.x - 0.01 && c.y >= r.y - 0.01);
            assert!(c.x + c.w <= r.x + r.w + 0.01 && c.y + c.h <= r.y + r.h + 0.01);
        }
    }

    #[test]
    fn cells_do_not_overlap_and_are_squarish() {
        let sizes: Vec<u64> = (1..=40).rev().map(|i| i * i).collect();
        let out = squarify(&sizes, Rect::new(0.0, 0.0, 800.0, 500.0));
        for (i, a) in out.iter().enumerate() {
            for b in &out[i + 1..] {
                let ox = (a.x + a.w).min(b.x + b.w) - a.x.max(b.x);
                let oy = (a.y + a.h).min(b.y + b.h) - a.y.max(b.y);
                assert!(ox <= 0.01 || oy <= 0.01, "клетки перекрываются");
            }
        }
        // Крупнейшие клетки не превращаются в полоски.
        for c in &out[..5] {
            let ratio = c.w.max(c.h) / c.w.min(c.h);
            assert!(ratio < 3.0, "соотношение {ratio}");
        }
    }

    #[test]
    fn zeros_and_empty() {
        assert!(squarify(&[], Rect::new(0.0, 0.0, 10.0, 10.0)).is_empty());
        let out = squarify(&[5, 0, 0], Rect::new(0.0, 0.0, 10.0, 10.0));
        assert_eq!(out[0].area(), 100.0);
        assert_eq!(out[1].area(), 0.0);
        let out = squarify(&[0, 0], Rect::new(0.0, 0.0, 10.0, 10.0));
        assert!(out.iter().all(|c| c.area() == 0.0));
    }

    #[test]
    fn nested_layout_and_hit() {
        let t = tempfile::tempdir().unwrap();
        let r = t.path();
        std::fs::create_dir_all(r.join("a/b")).unwrap();
        std::fs::write(r.join("a/b/big.bin"), vec![0u8; 60_000]).unwrap();
        std::fs::write(r.join("a/small.txt"), vec![0u8; 10_000]).unwrap();
        std::fs::write(r.join("top.iso"), vec![0u8; 30_000]).unwrap();
        let tree = crate::diskmap::scan(r, 2, &Default::default()).unwrap();
        let cells = layout(&tree, Tree::ROOT, Rect::new(0.0, 0.0, 600.0, 400.0));
        assert_eq!(cells[0].id, Tree::ROOT);
        assert!(cells[0].open);
        let big = tree.find(&r.join("a/b/big.bin")).unwrap();
        let c = cells.iter().find(|c| c.id == big).expect("файл на карте");
        assert_eq!(c.depth, 3);
        let (cx, cy) = (c.rect.x + c.rect.w / 2.0, c.rect.y + c.rect.h / 2.0);
        assert_eq!(cells[hit(&cells, cx, cy).unwrap()].id, big);
        // Файл занимает около 60 % внутренней площади корня (без заголовков и отступов).
        let share = c.rect.area() / cells[0].rect.area();
        assert!(share > 0.4 && share < 0.6, "{share}");
    }
}
