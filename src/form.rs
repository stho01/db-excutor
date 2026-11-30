//! Add/edit connection form: fields, keys, mouse, validation. Drawn by `ui::form`.

use db_xctr::config::{ConnectionConfig, DbKind, TlsMode};
use db_xctr::secrets::Change;

use crate::line_edit::LineEdit;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Field {
    Name,
    Kind,
    Host,
    Port,
    User,
    Database,
    Group,
    ReadOnly,
    Tls,
    Password,
    SavePassword,
}

impl Field {
    pub const ALL: [Field; 11] = [
        Field::Name,
        Field::Kind,
        Field::Host,
        Field::Port,
        Field::User,
        Field::Database,
        Field::Group,
        Field::ReadOnly,
        Field::Tls,
        Field::Password,
        Field::SavePassword,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Field::Name => "Name",
            Field::Kind => "Kind",
            Field::Host => "Host",
            Field::Port => "Port",
            Field::User => "User",
            Field::Database => "Database",
            Field::Group => "Group",
            Field::ReadOnly => "Read-only",
            Field::Tls => "TLS",
            Field::Password => "Password",
            Field::SavePassword => "Save password",
        }
    }

    /// Kind, checkboxes and TLS change with Space or a click; the rest take text.
    pub fn is_choice(self) -> bool {
        matches!(
            self,
            Field::Kind | Field::ReadOnly | Field::Tls | Field::SavePassword
        )
    }
}

/// What a key or click in the form asks the app to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    None,
    Save,
    Test,
    Cancel,
}

/// Button row, in this order; `ui::button_at` maps a click to one.
pub const BUTTONS: [(&str, Action); 3] = [
    ("[ Save ]", Action::Save),
    ("[ Test ]", Action::Test),
    ("[ Cancel ]", Action::Cancel),
];
/// Inner rows: one per field, then the message, the buttons and a hint.
pub const MESSAGE_ROW: usize = Field::ALL.len();
pub const BUTTON_ROW: usize = MESSAGE_ROW + 1;
pub const ROWS: usize = BUTTON_ROW + 2;
/// Width of the label column; values start here.
pub const LABEL_W: usize = 15;

pub struct Form {
    /// Index of the connection being edited; `None` adds one.
    pub editing: Option<usize>,
    pub name: String,
    pub kind: DbKind,
    pub host: String,
    pub port: String,
    pub user: String,
    pub database: String,
    pub group: String,
    pub read_only: bool,
    pub tls: TlsMode,
    pub password: String,
    pub save_password: bool,
    /// Typed into Port; otherwise it follows the kind's default.
    pub port_edited: bool,
    pub focus: usize,
    /// Cursor in the focused text field (`LineEdit::cursor`); at the end after a focus change.
    pub cursor: usize,
    /// (is_error, text): validation error or test result.
    pub message: Option<(bool, String)>,
    /// Id of the running connection test; answers for older ids are dropped.
    pub test_seq: Option<u64>,
}

impl Form {
    pub fn new() -> Form {
        let kind = DbKind::Postgres;
        Form {
            editing: None,
            name: String::new(),
            kind,
            host: "localhost".into(),
            port: kind.default_port().to_string(),
            user: String::new(),
            database: String::new(),
            group: String::new(),
            read_only: false,
            tls: TlsMode::default(),
            password: String::new(),
            save_password: true,
            port_edited: false,
            focus: 0,
            cursor: usize::MAX,
            message: None,
            test_seq: None,
        }
    }

    pub fn edit(index: usize, c: &ConnectionConfig) -> Form {
        Form {
            editing: Some(index),
            name: c.name.clone(),
            kind: c.kind,
            host: c.host.clone(),
            port: c.port.to_string(),
            user: c.user.clone(),
            database: c.database.clone().unwrap_or_default(),
            group: c.group.clone().unwrap_or_default(),
            read_only: c.read_only,
            tls: c.tls,
            port_edited: c.port != c.kind.default_port(),
            ..Form::new()
        }
    }

    pub fn field(&self) -> Field {
        Field::ALL[self.focus]
    }

    fn text_mut(&mut self) -> Option<&mut String> {
        Some(match self.field() {
            Field::Name => &mut self.name,
            Field::Host => &mut self.host,
            Field::Port => &mut self.port,
            Field::User => &mut self.user,
            Field::Database => &mut self.database,
            Field::Group => &mut self.group,
            Field::Password => &mut self.password,
            _ => return None,
        })
    }

    /// Value shown for a field (password masked).
    pub fn value(&self, f: Field) -> String {
        let check = |b: bool| if b { "[x]" } else { "[ ]" }.to_string();
        match f {
            Field::Name => self.name.clone(),
            Field::Kind => format!("{:?}", self.kind).to_lowercase(),
            Field::Host => self.host.clone(),
            Field::Port => self.port.clone(),
            Field::User => self.user.clone(),
            Field::Database => self.database.clone(),
            Field::Group => self.group.clone(),
            Field::ReadOnly => check(self.read_only),
            Field::Tls => self.tls.name().into(),
            Field::Password => "*".repeat(self.password.chars().count()),
            Field::SavePassword => check(self.save_password),
        }
    }

    fn set_kind(&mut self, kind: DbKind) {
        self.kind = kind;
        if !self.port_edited {
            self.port = kind.default_port().to_string();
        }
    }

    /// Space or a click on a choice field.
    pub fn toggle(&mut self) {
        match self.field() {
            Field::Kind => self.set_kind(match self.kind {
                DbKind::Postgres => DbKind::Mysql,
                DbKind::Mysql => DbKind::Postgres,
            }),
            Field::ReadOnly => self.read_only = !self.read_only,
            Field::Tls => {
                let i = TlsMode::ALL.iter().position(|&t| t == self.tls).unwrap();
                self.tls = TlsMode::ALL[(i + 1) % TlsMode::ALL.len()];
            }
            Field::SavePassword => self.save_password = !self.save_password,
            _ => {}
        }
    }

    fn move_focus(&mut self, delta: isize) {
        let n = Field::ALL.len() as isize;
        self.focus = (self.focus as isize + delta).rem_euclid(n) as usize;
        self.cursor = usize::MAX;
    }

    /// Runs `f` on the focused text field with the form's cursor.
    fn edit_text(&mut self, f: impl FnOnce(&mut LineEdit) -> bool) {
        let (field, cursor) = (self.field(), self.cursor);
        let Some(t) = self.text_mut() else { return };
        let mut e = LineEdit {
            text: std::mem::take(t),
            cursor,
        };
        let changed = f(&mut e);
        *t = e.text;
        self.cursor = e.cursor;
        if changed && field == Field::Port {
            self.port_edited = true;
        }
    }

    /// The focused text field as drawn: its value (password masked) with the cursor.
    pub fn focused_text(&self) -> Option<LineEdit> {
        let f = self.field();
        (!f.is_choice()).then(|| LineEdit {
            text: self.value(f),
            cursor: self.cursor,
        })
    }

    /// Pasted text goes into the focused text field at the cursor, line breaks dropped.
    pub fn paste(&mut self, s: &str) {
        self.edit_text(|e| {
            e.insert(s);
            true
        });
    }

    pub fn key(&mut self, key: KeyEvent) -> Action {
        // AltGr arrives as Ctrl+Alt on Windows: those are typed characters (e.g. '@').
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL)
            && !key.modifiers.contains(KeyModifiers::ALT);
        match key.code {
            KeyCode::Esc => return Action::Cancel,
            KeyCode::Enter => return Action::Save,
            KeyCode::Char('t') if ctrl => return Action::Test,
            KeyCode::Tab | KeyCode::Down => self.move_focus(1),
            KeyCode::BackTab | KeyCode::Up => self.move_focus(-1),
            KeyCode::Char(' ') if self.field().is_choice() => self.toggle(),
            _ => self.edit_text(|e| e.key(key)),
        }
        Action::None
    }

    /// A click at (dx, dy) inside the border: focuses a field (and toggles a choice) or
    /// presses a button.
    pub fn click(&mut self, dx: u16, dy: u16) -> Action {
        let row = dy as usize;
        if row < Field::ALL.len() {
            if row != self.focus {
                self.cursor = usize::MAX;
            }
            self.focus = row;
            if self.field().is_choice() {
                self.toggle();
            }
        } else if row == BUTTON_ROW {
            let labels = BUTTONS.map(|b| b.0);
            if let Some(i) = crate::ui::button_at(&labels, dx) {
                return BUTTONS[i].1;
            }
        }
        Action::None
    }

    /// The connection as entered, or what is wrong with it. `others`: the saved
    /// connections (the edited one is skipped for the unique-name check).
    pub fn validate(&self, others: &[ConnectionConfig]) -> Result<ConnectionConfig, String> {
        let name = self.name.trim();
        if name.is_empty() {
            return Err("name is empty".into());
        }
        if others
            .iter()
            .enumerate()
            .any(|(i, c)| Some(i) != self.editing && c.name == name)
        {
            return Err(format!("a connection named {name} exists"));
        }
        let host = self.host.trim();
        if host.is_empty() {
            return Err("host is empty".into());
        }
        let port = match self.port.trim().parse::<u16>() {
            Ok(p) if p > 0 => p,
            _ => return Err("port must be a number from 1 to 65535".into()),
        };
        let user = self.user.trim();
        if user.is_empty() {
            return Err("user is empty".into());
        }
        let database = self.database.trim();
        Ok(ConnectionConfig {
            name: name.into(),
            kind: self.kind,
            host: host.into(),
            port,
            user: user.into(),
            database: (!database.is_empty()).then(|| database.into()),
            read_only: self.read_only,
            tls: self.tls,
            group: db_xctr::config::normalize_group(Some(&self.group)),
        })
    }

    /// What saving does to the keyring. An empty password keeps a saved one.
    pub fn keyring_change(&self) -> Change {
        match (self.save_password, self.password.is_empty()) {
            (false, _) => Change::Remove,
            (true, true) => Change::Keep,
            (true, false) => Change::Set(self.password.clone()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn press(f: &mut Form, code: KeyCode) -> Action {
        f.key(KeyEvent::new(code, KeyModifiers::NONE))
    }

    fn type_str(f: &mut Form, s: &str) {
        for c in s.chars() {
            press(f, KeyCode::Char(c));
        }
    }

    fn goto(f: &mut Form, field: Field) {
        f.focus = Field::ALL.iter().position(|&x| x == field).unwrap();
    }

    #[test]
    fn navigation_wraps_both_ways() {
        let mut f = Form::new();
        press(&mut f, KeyCode::Up);
        assert_eq!(f.field(), Field::SavePassword);
        press(&mut f, KeyCode::Tab);
        assert_eq!(f.field(), Field::Name);
        press(&mut f, KeyCode::Down);
        press(&mut f, KeyCode::Down);
        assert_eq!(f.field(), Field::Host);
        press(&mut f, KeyCode::BackTab);
        assert_eq!(f.field(), Field::Kind);
        assert_eq!(press(&mut f, KeyCode::Enter), Action::Save);
        assert_eq!(press(&mut f, KeyCode::Esc), Action::Cancel);
        assert_eq!(
            f.key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::CONTROL)),
            Action::Test
        );
        f.focus = 0;
        f.key(KeyEvent::new(
            KeyCode::Char('@'),
            KeyModifiers::CONTROL | KeyModifiers::ALT,
        ));
        assert_eq!(f.name, "@");
    }

    #[test]
    fn port_follows_kind_until_edited() {
        let mut f = Form::new();
        assert_eq!(f.port, "5432");
        goto(&mut f, Field::Kind);
        press(&mut f, KeyCode::Char(' '));
        assert_eq!((f.kind, f.port.as_str()), (DbKind::Mysql, "3306"));
        goto(&mut f, Field::Port);
        press(&mut f, KeyCode::Backspace);
        type_str(&mut f, "7");
        goto(&mut f, Field::Kind);
        press(&mut f, KeyCode::Char(' '));
        assert_eq!((f.kind, f.port.as_str()), (DbKind::Postgres, "3307"));
        // Editing a connection on a non-default port keeps it.
        let c = Form::new().validate(&[]);
        assert!(c.is_err());
        let mut c = conn("x");
        c.port = 6000;
        let mut f = Form::edit(0, &c);
        goto(&mut f, Field::Kind);
        f.toggle();
        assert_eq!(f.port, "6000");
    }

    #[test]
    fn toggles_and_text() {
        let mut f = Form::new();
        type_str(&mut f, "my db");
        assert_eq!(f.name, "my db");
        goto(&mut f, Field::ReadOnly);
        press(&mut f, KeyCode::Char(' '));
        assert!(f.read_only);
        goto(&mut f, Field::Tls);
        for want in ["require", "verify-full", "disable", "prefer"] {
            press(&mut f, KeyCode::Char(' '));
            assert_eq!(f.value(Field::Tls), want);
        }
        goto(&mut f, Field::Password);
        type_str(&mut f, "a b");
        f.paste("c\r\n");
        assert_eq!(
            (f.password.as_str(), f.value(Field::Password).as_str()),
            ("a bc", "****")
        );
        goto(&mut f, Field::SavePassword);
        assert_eq!(f.keyring_change(), Change::Set("a bc".into()));
        press(&mut f, KeyCode::Char(' '));
        assert_eq!(f.keyring_change(), Change::Remove);
        // Clicks: a text row focuses, a choice row toggles, the button row presses.
        assert_eq!(f.click(20, 0), Action::None);
        assert_eq!(f.field(), Field::Name);
        f.click(20, 7);
        assert!(!f.read_only);
        assert_eq!(f.click(0, BUTTON_ROW as u16), Action::Save);
        assert_eq!(f.click(9, BUTTON_ROW as u16), Action::Test);
        assert_eq!(f.click(18, BUTTON_ROW as u16), Action::Cancel);
        assert_eq!(f.click(40, BUTTON_ROW as u16), Action::None);
    }

    #[test]
    fn cursor_moves_and_inserts_in_the_middle() {
        let mut f = Form::new();
        goto(&mut f, Field::Host);
        // Home, two right, insert, paste: in the middle of "localhost".
        for code in [KeyCode::Home, KeyCode::Right, KeyCode::Right] {
            press(&mut f, code);
        }
        type_str(&mut f, "X");
        f.paste("Y\n");
        assert_eq!(f.host, "loXYcalhost");
        press(&mut f, KeyCode::Delete);
        assert_eq!(f.host, "loXYalhost");
        let shown = f.focused_text().unwrap();
        assert_eq!((shown.text.as_str(), shown.cursor), ("loXYalhost", 4));
        // A new field starts with the cursor at its end.
        press(&mut f, KeyCode::Down);
        type_str(&mut f, "1");
        assert_eq!((f.port.as_str(), f.port_edited), ("54321", true));
        // Moving the cursor alone does not count as editing the port.
        let mut f = Form::new();
        goto(&mut f, Field::Port);
        press(&mut f, KeyCode::Left);
        assert!(!f.port_edited);
        // The password: edited at the cursor, drawn masked with the cursor on the mask.
        goto(&mut f, Field::Password);
        type_str(&mut f, "secret");
        press(&mut f, KeyCode::Home);
        type_str(&mut f, "my");
        assert_eq!(f.password, "mysecret");
        let shown = f.focused_text().unwrap();
        assert_eq!((shown.text.as_str(), shown.cursor), ("********", 2));
        // Choices have no text cursor.
        goto(&mut f, Field::Kind);
        assert!(f.focused_text().is_none());
    }

    fn conn(name: &str) -> ConnectionConfig {
        ConnectionConfig {
            name: name.into(),
            kind: DbKind::Postgres,
            host: "h".into(),
            port: 5432,
            user: "u".into(),
            database: None,
            read_only: false,
            tls: TlsMode::Prefer,
            group: None,
        }
    }

    #[test]
    fn validation() {
        let others = [conn("a"), conn("b")];
        let mut f = Form::new();
        let err = |f: &Form| f.validate(&others).unwrap_err();
        assert_eq!(err(&f), "name is empty");
        f.name = " a ".into();
        assert!(err(&f).contains("exists"));
        f.name = "c".into();
        f.host = " ".into();
        assert_eq!(err(&f), "host is empty");
        f.host = "db".into();
        for p in ["", "0", "65536", "x1"] {
            f.port = p.into();
            assert!(err(&f).starts_with("port"), "{p}");
        }
        f.port = "65535".into();
        assert_eq!(err(&f), "user is empty");
        f.user = "me".into();
        let c = f.validate(&others).unwrap();
        assert_eq!((c.name.as_str(), c.port, c.database), ("c", 65535, None));
        // Editing "a" may keep its own name but not take "b".
        let mut f = Form::edit(0, &others[0]);
        assert!(f.validate(&others).is_ok());
        f.name = "b".into();
        assert!(f.validate(&others).is_err());
        assert_eq!(Form::edit(0, &others[0]).keyring_change(), Change::Keep);
    }

    #[test]
    fn group_set_change_clear() {
        let mut f = Form::new();
        (f.name, f.user) = ("n".into(), "u".into());
        goto(&mut f, Field::Group);
        type_str(&mut f, " prod ");
        assert_eq!(f.validate(&[]).unwrap().group.as_deref(), Some("prod"));
        // Editing shows the saved group; change it, then clear it.
        let mut f = Form::edit(0, &f.validate(&[]).unwrap());
        assert_eq!(f.value(Field::Group), "prod");
        goto(&mut f, Field::Group);
        for _ in 0..4 {
            press(&mut f, KeyCode::Backspace);
        }
        type_str(&mut f, "test");
        assert_eq!(f.validate(&[]).unwrap().group.as_deref(), Some("test"));
        f.group = "  ".into();
        assert_eq!(f.validate(&[]).unwrap().group, None);
    }
}
