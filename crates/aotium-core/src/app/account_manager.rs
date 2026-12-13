//! The account manager overlay: the saved sessions and offline accounts,
//! switching between them, and removing one with the two-press confirmation.

use super::*;

/// The account manager's own state.
#[derive(Debug, Clone, Default)]
pub struct AccountsUi {
    pub selected: usize,
    /// Set after the first remove request; a second one deletes the file.
    pub confirm_delete: bool,
    /// Whether the page has been opened before. The cursor is only meaningful
    /// from the second visit on; the first one lands on the active account.
    visited: bool,
}

impl App {
    // ---- account manager ----

    pub fn open_accounts(&mut self) {
        // The list is re-read (files change while the page is closed), but the
        // cursor follows the row that was selected rather than the active
        // account: switching pages and back must not move it.
        let previous = self
            .pages
            .accounts_ui
            .visited
            .then(|| {
                self.library
                    .accounts
                    .get(self.pages.accounts_ui.selected)
                    .map(|account| account.file.clone())
            })
            .flatten();
        self.library.accounts = accounts::list(&self.env.accounts_dir);
        // Sessions and offline accounts are both files, so the file is the whole
        // identity here.
        let saved = |file: &std::path::Path| {
            self.library
                .accounts
                .iter()
                .position(|account| account.file == file)
        };
        self.pages.accounts_ui.selected = previous
            .as_deref()
            .and_then(saved)
            .or_else(|| match &self.library.account {
                Account::SignedIn { file, .. } | Account::Offline { file, .. } => saved(file),
                Account::SignedOut => None,
            })
            .unwrap_or(0);
        self.pages.accounts_ui.confirm_delete = false;
        self.pages.accounts_ui.visited = true;
        self.nav.screen = Screen::Accounts;
        self.feed.status = format!("账户 {} 个", self.library.accounts.len());
    }

    /// The account under the cursor, if the list is not empty.
    pub fn selected_account(&self) -> Option<SavedAccount> {
        self.library
            .accounts
            .get(self.pages.accounts_ui.selected)
            .cloned()
    }

    /// Make the highlighted account the active one.
    ///
    /// The flag on the file decides which kind it becomes: an offline account has
    /// no session, so it must never be refreshed before a launch.
    pub fn activate_selected_account(&mut self) {
        let Some(account) = self.selected_account() else {
            return;
        };
        self.set_account(Account::from_saved(&account));
        let label = self.library.account.label();
        self.feed.status = format!("当前账户 {label}");
        self.log(format!("切换账户：{label}"));
        self.pages.accounts_ui.confirm_delete = false;
    }

    /// Remove the highlighted account: first press asks, second press deletes.
    pub fn remove_selected_account(&mut self) {
        let Some(account) = self.selected_account() else {
            return;
        };
        if !self.pages.accounts_ui.confirm_delete {
            self.pages.accounts_ui.confirm_delete = true;
            self.feed.status = if account.offline {
                format!(
                    "再点一次「移除」删除离线账户 {}（会删除账户文件）",
                    account.name()
                )
            } else {
                format!("再点一次「移除」删除 {}（会删除凭据文件）", account.name())
            };
            return;
        }

        match std::fs::remove_file(&account.file) {
            Ok(()) => {
                self.log(format!(
                    "已移除账户 {}（{}）",
                    account.name(),
                    account.application
                ));
                self.feed.status = format!("已移除 {}", account.name());
            }
            Err(error) => {
                self.log(format!("移除失败：{error}"));
                self.feed.status = "移除失败".to_string();
                self.pages.accounts_ui.confirm_delete = false;
                return;
            }
        }

        let was_active = self.library.account.file() == Some(account.file.as_path());
        self.library.accounts = accounts::list(&self.env.accounts_dir);
        if was_active {
            self.set_account(Account::SignedOut);
        }
        if self.pages.accounts_ui.selected >= self.library.accounts.len() {
            self.pages.accounts_ui.selected = self.library.accounts.len().saturating_sub(1);
        }
        self.pages.accounts_ui.confirm_delete = false;
    }
}
