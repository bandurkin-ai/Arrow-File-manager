//! Раскладка «солнечных лучей» (sunburst): в центре — папка, вокруг кольцами её содержимое.
//! Угол дуги пропорционален размеру, каждое следующее кольцо — следующий уровень вложенности.

use crate::diskmap::Tree;

/// Дуга: узел, кольцо (1 — первое вокруг центра) и доли полного круга [a0, a1).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Arc {
    pub id: u32,
    pub depth: u16,
    pub a0: f32,
    pub a1: f32,
}

impl Arc {
    pub fn span(&self) -> f32 {
        self.a1 - self.a0
    }
}

/// Мельче этой доли круга дугу не рисуем (около 0,4°).
pub const MIN_SPAN: f32 = 0.001;
/// Предел дуг: сверх него кольца не читаются, а кадр тормозит.
pub const MAX_ARCS: usize = 40_000;

/// Раскладка поддерева `root` на `rings` колец. Порядок — по кольцам изнутри наружу,
/// внутри кольца — по кругу; крупные дети идут первыми (как в дереве).
pub fn layout(tree: &Tree, root: u32, rings: u16) -> Vec<Arc> {
    let mut out = Vec::new();
    let mut level = vec![(root, 0.0f32, 1.0f32)];
    for depth in 1..=rings {
        let mut next = Vec::new();
        for &(id, a0, a1) in &level {
            let total = tree.size(id);
            if total == 0 || !tree.is_dir(id) {
                continue;
            }
            let k = (a1 - a0) / total as f32;
            let mut a = a0;
            for c in tree.children(id) {
                let s = tree.size(c);
                let span = s as f32 * k;
                if span < MIN_SPAN {
                    // Дети отсортированы по убыванию: дальше только мельче.
                    break;
                }
                out.push(Arc {
                    id: c,
                    depth,
                    a0: a,
                    a1: a + span,
                });
                next.push((c, a, a + span));
                a += span;
                if out.len() >= MAX_ARCS {
                    return out;
                }
            }
        }
        if next.is_empty() {
            break;
        }
        level = next;
    }
    out
}

/// Дуга в кольце `depth` под долей круга `frac` (0 — «12 часов», по часовой стрелке).
pub fn hit(arcs: &[Arc], depth: u16, frac: f32) -> Option<usize> {
    arcs.iter()
        .position(|a| a.depth == depth && frac >= a.a0 && frac < a.a1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rings_split_by_size() {
        let t = tempfile::tempdir().unwrap();
        let r = t.path();
        std::fs::create_dir_all(r.join("a/b")).unwrap();
        std::fs::write(r.join("a/b/big.bin"), vec![0u8; 60_000]).unwrap();
        std::fs::write(r.join("a/small.txt"), vec![0u8; 10_000]).unwrap();
        std::fs::write(r.join("top.iso"), vec![0u8; 30_000]).unwrap();
        let tree = crate::diskmap::scan(r, 2, &Default::default()).unwrap();
        let arcs = layout(&tree, Tree::ROOT, 6);
        let id = |p: &str| tree.find(&r.join(p)).unwrap();
        let get = |p: &str| *arcs.iter().find(|a| a.id == id(p)).expect(p);
        let total = tree.size(Tree::ROOT) as f32;
        // Первое кольцо: «a» (70 %) раньше «top.iso» (30 %), вместе — весь круг.
        let (a, top) = (get("a"), get("top.iso"));
        assert_eq!((a.depth, top.depth), (1, 1));
        assert_eq!(a.a0, 0.0);
        assert!((a.span() - tree.size(id("a")) as f32 / total).abs() < 1e-4);
        assert!((top.a1 - 1.0).abs() < 1e-4);
        // Вложенные дуги лежат внутри родительской.
        let big = get("a/b/big.bin");
        assert_eq!(big.depth, 3);
        assert!(big.a0 >= a.a0 && big.a1 <= a.a1 + 1e-6);
        // Попадание по кольцу и углу.
        let mid = (big.a0 + big.a1) / 2.0;
        assert_eq!(arcs[hit(&arcs, 3, mid).unwrap()].id, big.id);
        assert!(hit(&arcs, 4, mid).is_none());
        // Колец не больше заказанного.
        assert!(layout(&tree, Tree::ROOT, 1).iter().all(|a| a.depth == 1));
    }

    #[test]
    fn tiny_items_are_skipped() {
        let t = tempfile::tempdir().unwrap();
        let r = t.path();
        std::fs::write(r.join("huge.bin"), vec![0u8; 2_000_000]).unwrap();
        std::fs::write(r.join("tiny.txt"), b"x").unwrap();
        let tree = crate::diskmap::scan(r, 1, &Default::default()).unwrap();
        let arcs = layout(&tree, Tree::ROOT, 4);
        assert_eq!(arcs.len(), 1);
        assert_eq!(arcs[0].id, tree.find(&r.join("huge.bin")).unwrap());
    }
}
