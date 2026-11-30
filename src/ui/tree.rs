//! Schema tree state: lazy children, expansion, selection and scrolling. No drawing here.

use db_xctr::db::{NodePath, SchemaNode};

#[derive(Debug, Default)]
pub enum Children {
    #[default]
    NotLoaded,
    Loading,
    Loaded(Vec<Node>),
}

#[derive(Debug)]
pub struct Node {
    pub item: SchemaNode,
    pub expanded: bool,
    pub children: Children,
}

impl Node {
    fn new(item: SchemaNode) -> Node {
        Node {
            item,
            expanded: false,
            children: Children::NotLoaded,
        }
    }

    /// Databases, schemas and tables have children; columns, indexes and foreign keys do not.
    pub fn expandable(&self) -> bool {
        self.name().is_some()
    }

    fn name(&self) -> Option<&str> {
        match &self.item {
            SchemaNode::Database { name }
            | SchemaNode::Schema { name }
            | SchemaNode::Table { name, .. } => Some(name),
            _ => None,
        }
    }
}

/// What to load for a tree node.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Load {
    /// The database list at the root (Postgres).
    Databases,
    /// Children of `path` from the connection to database `db`; `None`: the main
    /// connection, in a tree without a database level (MySQL).
    Node { db: Option<String>, path: NodePath },
}

impl Load {
    pub fn root(db: Option<String>) -> Load {
        Load::Node {
            db,
            path: NodePath::Root,
        }
    }
}

/// One visible line. `node` is `None` for the "loading…" placeholder.
pub struct Row<'a> {
    pub depth: usize,
    /// Child indexes from the root; a placeholder ends in `PLACEHOLDER`.
    pub path: Vec<usize>,
    pub node: Option<&'a Node>,
}

const PLACEHOLDER: usize = usize::MAX;

#[derive(Debug, Default)]
pub struct Tree {
    /// Databases (`db_level`, Postgres; schemas one level down) or MySQL databases, which
    /// the driver lists as schemas.
    pub root: Children,
    /// The root lists databases, each with its own connection.
    pub db_level: bool,
    /// Index path of the selected node. A node that is gone resolves to its nearest ancestor.
    selected: Vec<usize>,
    /// First visible row.
    pub offset: usize,
    /// Visible rows at the last draw, for keeping the selection in view.
    pub height: usize,
}

fn push_rows<'a>(c: &'a Children, depth: usize, prefix: &mut Vec<usize>, out: &mut Vec<Row<'a>>) {
    match c {
        Children::NotLoaded => {}
        Children::Loading => {
            let mut path = prefix.clone();
            path.push(PLACEHOLDER);
            out.push(Row {
                depth,
                path,
                node: None,
            });
        }
        Children::Loaded(nodes) => {
            for (i, n) in nodes.iter().enumerate() {
                prefix.push(i);
                out.push(Row {
                    depth,
                    path: prefix.clone(),
                    node: Some(n),
                });
                if n.expanded {
                    push_rows(&n.children, depth + 1, prefix, out);
                }
                prefix.pop();
            }
        }
    }
}

fn node<'a>(c: &'a Children, path: &[usize]) -> Option<&'a Node> {
    let (&first, rest) = path.split_first()?;
    let Children::Loaded(v) = c else { return None };
    let n = v.get(first)?;
    if rest.is_empty() {
        Some(n)
    } else {
        node(&n.children, rest)
    }
}

fn node_mut<'a>(c: &'a mut Children, path: &[usize]) -> Option<&'a mut Node> {
    let (&first, rest) = path.split_first()?;
    let Children::Loaded(v) = c else { return None };
    let n = v.get_mut(first)?;
    if rest.is_empty() {
        Some(n)
    } else {
        node_mut(&mut n.children, rest)
    }
}

/// The same object after a reload: same kind and name (a column's type may have changed).
fn same(a: &SchemaNode, b: &SchemaNode) -> bool {
    fn name(n: &SchemaNode) -> &str {
        match n {
            SchemaNode::Database { name }
            | SchemaNode::Schema { name }
            | SchemaNode::Table { name, .. }
            | SchemaNode::Column { name, .. }
            | SchemaNode::Index { name, .. }
            | SchemaNode::ForeignKey { name, .. } => name,
        }
    }
    std::mem::discriminant(a) == std::mem::discriminant(b) && name(a) == name(b)
}

fn position(c: &Children, name: &str) -> Option<usize> {
    match c {
        Children::Loaded(v) => v.iter().position(|n| n.name() == Some(name)),
        _ => None,
    }
}

impl Tree {
    /// Empties the tree; keeps the height from the last draw.
    pub fn clear(&mut self) {
        *self = Tree {
            height: self.height,
            ..Tree::default()
        };
    }

    /// The tree flattened to the rows that are visible when nothing scrolls.
    pub fn rows(&self) -> Vec<Row<'_>> {
        let mut out = Vec::new();
        push_rows(&self.root, 0, &mut Vec::new(), &mut out);
        out
    }

    /// Row index of the selection; the first row when nothing (left) is selected.
    pub fn selected(&self) -> Option<usize> {
        let rows = self.rows();
        let mut p = self.selected.as_slice();
        while !p.is_empty() {
            if let Some(i) = rows.iter().position(|r| r.path == p) {
                return Some(i);
            }
            p = &p[..p.len() - 1];
        }
        (!rows.is_empty()).then_some(0)
    }

    fn selected_path(&self) -> Option<Vec<usize>> {
        Some(self.rows()[self.selected()?].path.clone())
    }

    /// (database, schema, table) when a table or view is selected.
    pub fn selected_table(&self) -> Option<(Option<String>, String, String)> {
        match self.load_path(&self.selected_path()?)? {
            Load::Node {
                db,
                path: NodePath::Table { schema, table },
            } => Some((db, schema, table)),
            _ => None,
        }
    }

    /// The name of the selected database node.
    pub fn selected_database(&self) -> Option<String> {
        match &node(&self.root, &self.selected_path()?)?.item {
            SchemaNode::Database { name } => Some(name.clone()),
            _ => None,
        }
    }

    /// Selects database `name` and expands it unless it is expanded already. Returns what
    /// to load when its children were never loaded.
    pub fn open_database(&mut self, name: &str) -> Option<Load> {
        let i = position(&self.root, name)?;
        self.selected = vec![i];
        self.ensure_visible();
        let n = node(&self.root, &[i])?;
        if n.expanded { None } else { self.expand() }
    }

    /// Names of the loaded children of `at`'s node.
    pub fn loaded_names(&self, at: &Load) -> Option<Vec<String>> {
        let path = self.index_path(at)?;
        let c = if path.is_empty() {
            &self.root
        } else {
            &node(&self.root, &path)?.children
        };
        match c {
            Children::Loaded(v) => Some(
                v.iter()
                    .filter_map(|n| n.name().map(str::to_string))
                    .collect(),
            ),
            _ => None,
        }
    }

    pub fn select(&mut self, row: usize) {
        if let Some(path) = self.rows().get(row).map(|r| r.path.clone()) {
            self.selected = path;
        }
        self.ensure_visible();
    }

    pub fn move_by(&mut self, delta: isize) {
        let len = self.rows().len();
        if let Some(cur) = self.selected() {
            self.select(cur.saturating_add_signed(delta).min(len - 1));
        }
    }

    /// Scrolls without moving the selection (mouse wheel).
    pub fn scroll(&mut self, delta: isize) {
        let max = self.rows().len().saturating_sub(self.height);
        self.offset = self.offset.saturating_add_signed(delta).min(max);
    }

    fn ensure_visible(&mut self) {
        let Some(sel) = self.selected() else { return };
        if sel < self.offset {
            self.offset = sel;
        } else if self.height > 0 && sel >= self.offset + self.height {
            self.offset = sel + 1 - self.height;
        }
    }

    /// What to ask the driver for to load the children at `path`.
    fn load_path(&self, path: &[usize]) -> Option<Load> {
        let name = |p: &[usize]| node(&self.root, p)?.name().map(str::to_string);
        // Below a database the levels are those of a tree without one.
        let skip = usize::from(self.db_level);
        let db = match path.first() {
            None if self.db_level => return Some(Load::Databases),
            Some(&d) if self.db_level => Some(name(&[d])?),
            _ => None,
        };
        let path = match path.len().checked_sub(skip)? {
            0 => NodePath::Root,
            1 => NodePath::Schema(name(path)?),
            2 => NodePath::Table {
                schema: name(&path[..path.len() - 1])?,
                table: name(path)?,
            },
            _ => return None,
        };
        Some(Load::Node { db, path })
    }

    /// Inverse of `load_path`: finds the node by name, so results survive index shifts.
    fn index_path(&self, at: &Load) -> Option<Vec<usize>> {
        let (mut out, path) = match at {
            Load::Databases => return Some(vec![]),
            Load::Node { db: Some(d), path } => (vec![position(&self.root, d)?], path),
            Load::Node { db: None, path } => (vec![], path),
        };
        let names: Vec<&String> = match path {
            NodePath::Root => vec![],
            NodePath::Schema(s) => vec![s],
            NodePath::Table { schema, table } => vec![schema, table],
        };
        for n in names {
            let c = if out.is_empty() {
                &self.root
            } else {
                &node(&self.root, &out)?.children
            };
            out.push(position(c, n)?);
        }
        Some(out)
    }

    fn children_mut(&mut self, path: &[usize]) -> Option<&mut Children> {
        if path.is_empty() {
            Some(&mut self.root)
        } else {
            node_mut(&mut self.root, path).map(|n| &mut n.children)
        }
    }

    /// Expands the selected node, or moves into it when it is already expanded.
    /// Returns what to load when its children were never loaded.
    pub fn expand(&mut self) -> Option<Load> {
        let path = self.selected_path()?;
        let n = node_mut(&mut self.root, &path).filter(|n| n.expandable())?;
        if n.expanded {
            if !matches!(&n.children, Children::Loaded(v) if v.is_empty()) {
                self.move_by(1);
            }
            return None;
        }
        n.expanded = true;
        if !matches!(n.children, Children::NotLoaded) {
            return None;
        }
        n.children = Children::Loading;
        self.load_path(&path)
    }

    /// Collapses the selected node, or selects its parent when there is nothing to collapse.
    pub fn collapse(&mut self) {
        let Some(path) = self.selected_path() else {
            return;
        };
        match node_mut(&mut self.root, &path) {
            Some(n) if n.expanded => n.expanded = false,
            _ if path.len() > 1 => {
                self.selected = path[..path.len() - 1].to_vec();
                self.ensure_visible();
            }
            _ => {}
        }
    }

    pub fn toggle(&mut self) -> Option<Load> {
        let path = self.selected_path()?;
        if node(&self.root, &path).is_some_and(|n| n.expanded) {
            self.collapse();
            None
        } else {
            self.expand()
        }
    }

    /// Reloads the selected node, or the nearest expandable ancestor (the root at the top).
    pub fn refresh(&mut self) -> Option<Load> {
        let mut path = self.selected_path().unwrap_or_default();
        while !path.is_empty() && !node(&self.root, &path).is_some_and(Node::expandable) {
            path.pop();
        }
        if let Some(n) = node_mut(&mut self.root, &path) {
            n.expanded = true;
        }
        // Loaded children stay until the new ones arrive, so `loaded` can keep them open.
        let c = self.children_mut(&path)?;
        if !matches!(c, Children::Loaded(_)) {
            *c = Children::Loading;
        }
        self.load_path(&path)
    }

    /// Stores a driver result. `None` (an error) collapses the node so it can be retried.
    /// On a reload, children that were expanded stay expanded, showing their old children
    /// until their own reload (returned, to load) brings new ones; so a whole open subtree
    /// stays open, level by level. The selection follows its node to its new index, or
    /// falls back to the nearest ancestor that is still there.
    pub fn loaded(&mut self, at: &Load, items: Option<Vec<SchemaNode>>) -> Vec<Load> {
        let Some(path) = self.index_path(at) else {
            return Vec::new();
        };
        // The selected nodes below `path`, to find again by kind and name.
        let below: Vec<SchemaNode> = if self.selected.starts_with(&path) {
            (path.len() + 1..=self.selected.len())
                .map_while(|k| node(&self.root, &self.selected[..k]).map(|n| n.item.clone()))
                .collect()
        } else {
            Vec::new()
        };
        let failed = items.is_none();
        let mut reopen = Vec::new();
        if let Some(c) = self.children_mut(&path) {
            let mut old = match std::mem::take(c) {
                Children::Loaded(v) => v,
                _ => Vec::new(),
            };
            *c = match items {
                Some(items) => Children::Loaded(
                    items
                        .into_iter()
                        .enumerate()
                        .map(|(i, item)| {
                            let mut n = Node::new(item);
                            if let Some(o) = old.iter_mut().find(|o| same(&o.item, &n.item))
                                && o.expanded
                            {
                                n.expanded = true;
                                n.children = match std::mem::take(&mut o.children) {
                                    loaded @ Children::Loaded(_) => loaded,
                                    _ => Children::Loading,
                                };
                                reopen.push(i);
                            }
                            n
                        })
                        .collect(),
                ),
                None => Children::NotLoaded,
            };
        }
        if let Some(n) = node_mut(&mut self.root, &path).filter(|_| failed) {
            n.expanded = false;
        }
        if !below.is_empty() {
            let mut p = path.clone();
            for item in &below {
                let c = if p.is_empty() {
                    &self.root
                } else {
                    &node(&self.root, &p).unwrap().children
                };
                let Children::Loaded(v) = c else { break };
                let Some(i) = v.iter().position(|n| same(&n.item, item)) else {
                    break;
                };
                p.push(i);
            }
            self.selected = p;
            self.ensure_visible();
        }
        reopen
            .into_iter()
            .filter_map(|i| self.load_path(&[path.as_slice(), &[i]].concat()))
            .collect()
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    pub fn schema(name: &str) -> SchemaNode {
        SchemaNode::Schema { name: name.into() }
    }
    pub fn table(name: &str, view: bool) -> SchemaNode {
        SchemaNode::Table {
            name: name.into(),
            view,
        }
    }
    pub fn column(name: &str, pk: bool) -> SchemaNode {
        SchemaNode::Column {
            name: name.into(),
            data_type: "integer".into(),
            nullable: !pk,
            primary_key: pk,
        }
    }

    fn labels(t: &Tree) -> Vec<String> {
        t.rows()
            .iter()
            .map(|r| {
                let name = match r.node.map(|n| &n.item) {
                    None => "…",
                    Some(
                        SchemaNode::Database { name }
                        | SchemaNode::Schema { name }
                        | SchemaNode::Table { name, .. },
                    ) => name,
                    Some(SchemaNode::Column { name, .. }) => name,
                    Some(_) => "?",
                };
                format!("{}{name}", " ".repeat(r.depth))
            })
            .collect()
    }

    /// public, shop (expanded: customers, orders_view), with customers selected.
    pub fn sample() -> Tree {
        let mut t = Tree::default();
        t.loaded(
            &at(NodePath::Root),
            Some(vec![schema("public"), schema("shop")]),
        );
        t.move_by(1);
        assert_eq!(t.expand(), Some(at(NodePath::Schema("shop".into()))));
        t.loaded(
            &at(NodePath::Schema("shop".into())),
            Some(vec![table("customers", false), table("orders_view", true)]),
        );
        t.move_by(1);
        t
    }

    #[test]
    fn flatten_and_lazy_expand() {
        let mut t = Tree::default();
        assert!(t.rows().is_empty());
        assert_eq!(t.selected(), None);
        t.root = Children::Loading;
        assert_eq!(labels(&t), ["…"]);

        let mut t = sample();
        assert_eq!(labels(&t), ["public", "shop", " customers", " orders_view"]);
        assert_eq!(t.selected(), Some(2));

        let table_path = table_path_of("customers");

        assert_eq!(t.expand(), Some(table_path.clone()));
        assert_eq!(labels(&t)[3], "  …");
        t.loaded(
            &table_path,
            Some(vec![column("id", true), column("name", false)]),
        );
        assert_eq!(
            labels(&t),
            [
                "public",
                "shop",
                " customers",
                "  id",
                "  name",
                " orders_view"
            ]
        );
        // Columns are leaves.
        t.move_by(1);
        assert_eq!(t.expand(), None);
        assert_eq!(t.selected(), Some(3));
    }

    #[test]
    fn collapse_keeps_children_and_moves_to_parent() {
        let mut t = sample();
        t.collapse(); // customers is not expanded: go to shop
        assert_eq!(t.selected(), Some(1));
        t.collapse();
        assert_eq!(labels(&t), ["public", "shop"]);
        // Already loaded: expanding again needs no load and Right then moves into it.
        assert_eq!(t.toggle(), None);
        assert_eq!(labels(&t).len(), 4);
        assert_eq!(t.expand(), None);
        assert_eq!(t.selected(), Some(2));
    }

    #[test]
    fn selection_survives_collapse_of_ancestor() {
        let mut t = sample();
        t.move_by(1); // orders_view
        // Collapsing shop from elsewhere hides the selection: it falls back to shop.
        if let Some(n) = node_mut(&mut t.root, &[1]) {
            n.expanded = false;
        }
        assert_eq!(t.selected(), Some(1));
    }

    #[test]
    fn failed_load_collapses_and_refresh_reloads() {
        let mut t = sample();
        let p = t.expand().unwrap();
        t.loaded(&p, None);
        assert!(!node(&t.root, &[1, 0]).unwrap().expanded);
        assert_eq!(t.selected(), Some(2));
        // r on a table reloads it; on a column it reloads the table.
        assert_eq!(t.refresh(), Some(p.clone()));
        t.loaded(&p, Some(vec![column("id", true)]));
        t.move_by(1);
        assert_eq!(t.refresh(), Some(p));
    }

    #[test]
    fn refresh_keeps_expanded_nodes_open() {
        let mut t = sample();
        let tp = t.expand().unwrap();
        t.loaded(&tp, Some(vec![column("id", true)]));
        t.move_by(-1); // shop
        let shop = at(NodePath::Schema("shop".into()));
        assert_eq!(t.refresh(), Some(shop.clone()));
        // The old children stay visible while the reload runs.
        assert_eq!(labels(&t).len(), 5);
        let again = t.loaded(
            &shop,
            Some(vec![table("customers", false), table("new_table", false)]),
        );
        assert_eq!(again, [table_path_of("customers")]);
        // Its old columns show until its own reload arrives.
        assert_eq!(
            labels(&t),
            ["public", "shop", " customers", "  id", " new_table"]
        );
        assert!(
            t.loaded(&again[0], Some(vec![column("id", true)]))
                .is_empty()
        );
        assert_eq!(labels(&t)[3], "  id");
        assert_eq!(t.selected(), Some(1));
    }

    #[test]
    fn reload_keeps_nested_open_nodes_selection_and_scroll() {
        let db = |name: &str| SchemaNode::Database { name: name.into() };
        let on = |d: &str, path: NodePath| Load::Node {
            db: Some(d.into()),
            path,
        };
        let shop = NodePath::Schema("shop".into());
        let orders = NodePath::Table {
            schema: "shop".into(),
            table: "orders".into(),
        };
        let mut t = Tree {
            db_level: true,
            height: 4,
            ..Tree::default()
        };
        t.loaded(&Load::Databases, Some(vec![db("postgres"), db("test")]));
        let test = Load::root(Some("test".into()));
        assert_eq!(t.open_database("test"), Some(test.clone()));
        t.loaded(&test, Some(vec![schema("public"), schema("shop")]));
        t.move_by(2); // shop
        assert_eq!(t.expand(), Some(on("test", shop.clone())));
        t.loaded(
            &on("test", shop.clone()),
            Some(vec![table("customers", false), table("orders", false)]),
        );
        t.move_by(2); // orders
        assert_eq!(t.expand(), Some(on("test", orders.clone())));
        t.loaded(
            &on("test", orders.clone()),
            Some(vec![column("id", true), column("total", false)]),
        );
        t.move_by(2); // total
        t.scroll(2);
        let before = [
            "postgres",
            "test",
            " public",
            " shop",
            "  customers",
            "  orders",
            "   id",
            "   total",
        ];
        assert_eq!(labels(&t), before);
        assert_eq!((t.selected(), t.offset), (Some(7), 4));

        // r on the database: it stays open, all the way down, while the reload runs, and
        // nothing scrolls.
        t.select(1);
        assert_eq!(t.offset, 1);
        assert_eq!(t.refresh(), Some(test.clone()));
        assert_eq!(
            (labels(&t), t.offset),
            (before.map(String::from).to_vec(), 1)
        );
        t.select(7); // the user moves on to total meanwhile
        // The schemas come back with a new one before shop: indexes shift.
        let again = t.loaded(
            &test,
            Some(vec![schema("audit"), schema("public"), schema("shop")]),
        );
        assert_eq!(again, [on("test", shop.clone())]);
        assert_eq!(labels(&t)[2..5], [" audit", " public", " shop"]);
        assert_eq!(labels(&t)[8], "   total");
        // Still total, scrolled by the one row inserted above it.
        assert_eq!((t.selected(), t.offset), (Some(8), 5));
        // shop: customers is gone, orders stays open and reloads.
        let again = t.loaded(
            &on("test", shop.clone()),
            Some(vec![table("orders", false)]),
        );
        assert_eq!(again, [on("test", orders.clone())]);
        assert_eq!(t.selected(), Some(7));
        // orders: total is gone, the selection falls back to orders.
        let again = t.loaded(&on("test", orders), Some(vec![column("id", true)]));
        assert!(again.is_empty());
        assert_eq!(
            labels(&t),
            [
                "postgres", "test", " audit", " public", " shop", "  orders", "   id"
            ]
        );
        assert_eq!((t.selected(), t.offset), (Some(5), 5));
    }

    fn at(path: NodePath) -> Load {
        Load::Node { db: None, path }
    }

    fn table_path_of(name: &str) -> Load {
        at(NodePath::Table {
            schema: "shop".into(),
            table: name.into(),
        })
    }

    #[test]
    fn database_level() {
        let mut t = Tree {
            db_level: true,
            ..Tree::default()
        };
        assert_eq!(t.refresh(), Some(Load::Databases));
        let db = |name: &str| SchemaNode::Database { name: name.into() };
        t.loaded(&Load::Databases, Some(vec![db("postgres"), db("test")]));
        assert_eq!(t.selected_database().as_deref(), Some("postgres"));
        let test = Load::root(Some("test".into()));
        assert_eq!(t.open_database("test"), Some(test.clone()));
        assert_eq!(t.selected(), Some(1));
        // Opening an expanded database again only selects it.
        assert_eq!(t.open_database("test"), None);
        t.loaded(&test, Some(vec![schema("public"), schema("shop")]));
        assert_eq!(labels(&t), ["postgres", "test", " public", " shop"]);
        assert_eq!(t.loaded_names(&test).unwrap(), ["public", "shop"]);
        t.move_by(2);
        let shop = Load::Node {
            db: Some("test".into()),
            path: NodePath::Schema("shop".into()),
        };
        assert_eq!(t.expand(), Some(shop.clone()));
        t.loaded(&shop, Some(vec![table("customers", false)]));
        t.move_by(1);
        assert_eq!(
            t.selected_table(),
            Some((Some("test".into()), "shop".into(), "customers".into()))
        );
        assert_eq!(
            t.expand(),
            Some(Load::Node {
                db: Some("test".into()),
                path: NodePath::Table {
                    schema: "shop".into(),
                    table: "customers".into()
                }
            })
        );
        // A database that fails to load collapses so it can be retried.
        t.select(0);
        let pg = Load::root(Some("postgres".into()));
        assert_eq!(t.expand(), Some(pg.clone()));
        t.loaded(&pg, None);
        assert_eq!(labels(&t)[..2], ["postgres", "test"]);
        assert_eq!(t.expand(), Some(pg));
    }

    #[test]
    fn move_clamps_and_scrolls_into_view() {
        let mut t = Tree::default();
        t.loaded(
            &at(NodePath::Root),
            Some((0..10).map(|i| schema(&format!("s{i}"))).collect()),
        );
        t.height = 3;
        t.move_by(-1);
        assert_eq!((t.selected(), t.offset), (Some(0), 0));
        t.move_by(4);
        assert_eq!((t.selected(), t.offset), (Some(4), 2));
        t.move_by(100);
        assert_eq!((t.selected(), t.offset), (Some(9), 7));
        t.move_by(-8);
        assert_eq!((t.selected(), t.offset), (Some(1), 1));
        // The wheel scrolls without moving the selection, within bounds.
        t.scroll(3);
        assert_eq!((t.selected(), t.offset), (Some(1), 4));
        t.scroll(100);
        assert_eq!(t.offset, 7);
        t.scroll(-100);
        assert_eq!(t.offset, 0);
    }
}
