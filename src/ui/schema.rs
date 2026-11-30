use db_xctr::db::SchemaNode;
use ratatui::{
    Frame,
    layout::Rect,
    style::Stylize,
    text::{Line, Span},
    widgets::Paragraph,
};

use super::selected_style;
use super::tree::{Children, Row};
use crate::app::{App, Panel};

/// Draws the visible slice of the schema tree into `area`, the panel inside its border.
pub fn draw(frame: &mut Frame, area: Rect, app: &mut App) {
    let hint = match (&app.active, &app.tree.root) {
        (None, _) => Some("Not connected. Pick a connection and press Enter."),
        (Some(_), Children::NotLoaded) => Some("Schema not loaded. r: retry"),
        _ => None,
    };
    if let Some(hint) = hint {
        frame.render_widget(Paragraph::new(hint.dark_gray()), area);
        return;
    }

    let tree = &mut app.tree;
    let height = area.height as usize;
    tree.height = height;
    tree.offset = tree.offset.min(tree.rows().len().saturating_sub(height));
    let selected = tree.selected();
    let focused = app.focus == Panel::Schema;
    let current = app.active.as_ref().and_then(|a| a.database.as_deref());
    let lines: Vec<Line> = tree
        .rows()
        .iter()
        .enumerate()
        .skip(tree.offset)
        .take(height)
        .map(|(i, r)| {
            let line = row_line(r, current);
            if selected == Some(i) {
                line.style(selected_style(focused))
            } else {
                line
            }
        })
        .collect();
    frame.render_widget(Paragraph::new(lines), area);
}

/// Two columns per depth level, then the arrow (or blanks for a leaf), then the label.
/// `current`: the database the editor's queries go to, marked.
fn row_line(r: &Row, current: Option<&str>) -> Line<'static> {
    let mut spans = vec![Span::raw("  ".repeat(r.depth))];
    let Some(n) = r.node else {
        spans.push("  loading…".dark_gray());
        return Line::from(spans);
    };
    spans.push(Span::raw(match (n.expandable(), n.expanded) {
        (false, _) => "  ",
        (true, false) => "▸ ",
        (true, true) => "▾ ",
    }));
    match n.item.clone() {
        SchemaNode::Database { name } => {
            let here = current == Some(name.as_str());
            spans.push(name.bold());
            if here {
                spans.push(" (current)".green());
            }
        }
        SchemaNode::Schema { name } => spans.push(name.bold()),
        SchemaNode::Table { name, view: false } => spans.push(name.into()),
        SchemaNode::Table { name, view: true } => {
            spans.extend([name.cyan().italic(), " view".dark_gray()])
        }
        SchemaNode::Column {
            name,
            data_type,
            nullable,
            primary_key,
        } => {
            spans.extend([name.into(), format!(" {data_type}").dark_gray()]);
            if !nullable {
                spans.push(" not null".dark_gray());
            }
            if primary_key {
                spans.push(" PK".yellow().bold());
            }
        }
        SchemaNode::Index {
            name,
            columns,
            unique,
        } => {
            let unique = if unique { " unique" } else { "" };
            spans.extend([
                "ix ".magenta(),
                name.into(),
                format!(" ({columns}){unique}").dark_gray(),
            ]);
        }
        SchemaNode::ForeignKey { name, definition } => {
            spans.extend([
                "fk ".blue(),
                name.into(),
                format!(" {definition}").dark_gray(),
            ]);
        }
    }
    Line::from(spans)
}
