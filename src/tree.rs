//! Compact size tree shared by the MFT reader and the directory walker.

#[derive(Clone, Copy, Default)]
pub struct Node {
    pub size: u64,
    pub name_off: u32,
    pub name_len: u32,
    /// Max last-modified time in the subtree (unix seconds).
    pub mtime: u32,
    /// Recursive file count.
    pub files: u32,
    pub parent: u32,
    pub first: u32,
    pub count: u32,
    pub is_dir: bool,
}

pub struct Tree {
    pub nodes: Vec<Node>,
    pub names: String,
    /// kids[first..first+count] = child node ids sorted by size desc.
    pub kids: Vec<u32>,
}

/// Flat records with parent links (record id space of the producer).
#[derive(Default)]
pub struct FlatInput {
    pub parent: Vec<u32>,
    pub size: Vec<u64>,
    pub mtime: Vec<u32>,
    pub is_dir: Vec<bool>,
    pub valid: Vec<bool>,
    pub name_off: Vec<u32>,
    pub name_len: Vec<u32>,
    pub names: String,
    pub root: u32,
}

impl FlatInput {
    pub fn with_len(n: usize) -> Self {
        FlatInput {
            parent: vec![u32::MAX; n],
            size: vec![0; n],
            mtime: vec![0; n],
            is_dir: vec![false; n],
            valid: vec![false; n],
            name_off: vec![0; n],
            name_len: vec![0; n],
            names: String::new(),
            root: 0,
        }
    }
    pub fn set_name(&mut self, i: usize, name: &str) {
        self.name_off[i] = self.names.len() as u32;
        self.name_len[i] = name.len() as u32;
        self.names.push_str(name);
    }
}

pub const ROOT: u32 = 0;

impl Tree {
    pub fn name(&self, i: u32) -> &str {
        let n = &self.nodes[i as usize];
        &self.names[n.name_off as usize..(n.name_off + n.name_len) as usize]
    }

    pub fn children(&self, i: u32) -> &[u32] {
        let n = &self.nodes[i as usize];
        &self.kids[n.first as usize..(n.first + n.count) as usize]
    }

    pub fn node(&self, i: u32) -> &Node {
        &self.nodes[i as usize]
    }

    pub fn path(&self, i: u32) -> String {
        let mut parts = Vec::new();
        let mut cur = i;
        while cur != ROOT {
            parts.push(self.name(cur));
            cur = self.nodes[cur as usize].parent;
        }
        let mut s = String::from("C:");
        for p in parts.iter().rev() {
            s.push('\\');
            s.push_str(p);
        }
        if s.len() == 2 {
            s.push('\\');
        }
        s
    }

    pub fn child_named(&self, i: u32, name: &str) -> Option<u32> {
        self.children(i).iter().copied().find(|&c| {
            let n = self.name(c);
            n.eq_ignore_ascii_case(name) || (!n.is_ascii() && n.to_lowercase() == name.to_lowercase())
        })
    }

    /// Look up `C:\a\b` (case-insensitive).
    pub fn find(&self, path: &str) -> Option<u32> {
        let p = path.strip_prefix(r"\\?\").unwrap_or(path);
        let mut comps = p.split(['\\', '/']).filter(|c| !c.is_empty());
        let drive = comps.next()?;
        if !drive.eq_ignore_ascii_case("c:") {
            return None;
        }
        let mut cur = ROOT;
        for c in comps {
            cur = self.child_named(cur, c)?;
        }
        Some(cur)
    }

    pub fn file_count(&self) -> u64 {
        self.nodes[ROOT as usize].files as u64
    }
}

/// Build the arena tree by BFS from `input.root`, skipping excluded paths.
pub fn build(input: FlatInput, exclude: impl Fn(&str) -> bool) -> Tree {
    let n = input.parent.len();
    let root = input.root as usize;

    // CSR children lists.
    let mut start = vec![0u32; n + 1];
    for i in 0..n {
        if input.valid[i] && i != root {
            let p = input.parent[i] as usize;
            if p < n {
                start[p + 1] += 1;
            }
        }
    }
    for i in 0..n {
        start[i + 1] += start[i];
    }
    let mut fill = start.clone();
    let mut csr = vec![0u32; start[n] as usize];
    for i in 0..n {
        if input.valid[i] && i != root {
            let p = input.parent[i] as usize;
            if p < n {
                csr[fill[p] as usize] = i as u32;
                fill[p] += 1;
            }
        }
    }
    drop(fill);

    let mut nodes: Vec<Node> = Vec::with_capacity(n.min(8_000_000));
    let mut names = String::with_capacity(input.names.len());
    let mut src: Vec<u32> = Vec::with_capacity(n.min(8_000_000));
    let mut paths: Vec<String> = Vec::with_capacity(n.min(8_000_000));

    nodes.push(Node {
        size: 0,
        name_off: 0,
        name_len: 2,
        mtime: input.mtime.get(root).copied().unwrap_or(0),
        files: 0,
        parent: u32::MAX,
        first: 0,
        count: 0,
        is_dir: true,
    });
    names.push_str("C:");
    src.push(root as u32);
    paths.push("C:".into());

    let mut qi = 0usize;
    while qi < nodes.len() {
        let first = nodes.len() as u32;
        if nodes[qi].is_dir {
            let s = src[qi] as usize;
            let parent_path = std::mem::take(&mut paths[qi]);
            for &c in &csr[start[s] as usize..start[s + 1] as usize] {
                let c = c as usize;
                let off = input.name_off[c] as usize;
                let nm = &input.names[off..off + input.name_len[c] as usize];
                let is_dir = input.is_dir[c];
                let child_path = if is_dir || qi == 0 {
                    let p = format!("{parent_path}\\{nm}");
                    if exclude(&p) {
                        continue;
                    }
                    p
                } else {
                    String::new()
                };
                nodes.push(Node {
                    size: if is_dir { 0 } else { input.size[c] },
                    name_off: names.len() as u32,
                    name_len: nm.len() as u32,
                    mtime: input.mtime[c],
                    files: if is_dir { 0 } else { 1 },
                    parent: qi as u32,
                    first: 0,
                    count: 0,
                    is_dir,
                });
                names.push_str(nm);
                src.push(c as u32);
                paths.push(if is_dir { child_path } else { String::new() });
            }
        }
        nodes[qi].first = first;
        nodes[qi].count = nodes.len() as u32 - first;
        qi += 1;
    }
    drop(paths);
    drop(src);
    drop(csr);

    // Aggregate bottom-up (BFS order => children after parents).
    for i in (1..nodes.len()).rev() {
        let Node { size, files, mtime, parent, .. } = nodes[i];
        let p = &mut nodes[parent as usize];
        p.size += size;
        p.files += files;
        p.mtime = p.mtime.max(mtime);
    }

    let mut kids: Vec<u32> = (0..nodes.len() as u32).collect();
    for nd in &nodes {
        if nd.count > 1 {
            let r = &mut kids[nd.first as usize..(nd.first + nd.count) as usize];
            r.sort_unstable_by(|a, b| nodes[*b as usize].size.cmp(&nodes[*a as usize].size));
        }
    }
    Tree { nodes, names, kids }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn build_small() {
        // 0=root, 1=dir a, 2=file a\x (10), 3=file y (5), 4=dir Windows (excluded), 5=file in Windows
        let mut f = FlatInput::with_len(6);
        let spec = [
            (0u32, "C:", true, 0u64),
            (0, "a", true, 0),
            (1, "x", false, 10),
            (0, "y", false, 5),
            (0, "Windows", true, 0),
            (4, "big", false, 1000),
        ];
        for (i, (p, nm, d, s)) in spec.iter().enumerate() {
            f.parent[i] = *p;
            f.set_name(i, nm);
            f.is_dir[i] = *d;
            f.size[i] = *s;
            f.valid[i] = true;
        }
        let t = build(f, |p| crate::safety::safety().is_excluded(p));
        assert_eq!(t.node(ROOT).size, 15);
        assert_eq!(t.node(ROOT).files, 2);
        let a = t.find(r"C:\A").unwrap();
        assert_eq!(t.path(a), r"C:\a");
        assert_eq!(t.children(ROOT)[0], a);
        assert!(t.find(r"C:\Windows").is_none());
    }
}
