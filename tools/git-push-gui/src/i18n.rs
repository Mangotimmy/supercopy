#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Language {
    ZhTw,
    ZhCn,
    En,
}

impl Language {
    pub const ALL: [Language; 3] = [Language::ZhTw, Language::ZhCn, Language::En];

    pub fn code(self) -> &'static str {
        match self {
            Language::ZhTw => "zh-TW",
            Language::ZhCn => "zh-CN",
            Language::En => "en",
        }
    }

    pub fn display_name(self) -> &'static str {
        match self {
            Language::ZhTw => "繁體中文",
            Language::ZhCn => "简体中文",
            Language::En => "English",
        }
    }

    pub fn from_code(code: &str) -> Self {
        let low = code.to_ascii_lowercase();
        if low.starts_with("zh-tw")
            || low.starts_with("zh-hk")
            || low.starts_with("zh-mo")
            || low.contains("hant")
        {
            Language::ZhTw
        } else if low.starts_with("zh") {
            Language::ZhCn
        } else {
            Language::En
        }
    }

    pub fn detect_system() -> Self {
        sys_locale::get_locale()
            .map(|loc| Self::from_code(&loc))
            .unwrap_or(Language::En)
    }
}

#[derive(Debug, Clone)]
pub struct I18n {
    lang: Language,
}

impl I18n {
    pub fn new(saved_code: Option<&str>) -> Self {
        let lang = saved_code
            .map(Language::from_code)
            .unwrap_or_else(Language::detect_system);
        Self { lang }
    }

    pub fn language(&self) -> Language {
        self.lang
    }

    pub fn set_language(&mut self, lang: Language) {
        self.lang = lang;
    }

    pub fn t(&self, key: &str) -> &'static str {
        match self.lang {
            Language::ZhTw => lookup_zh_tw(key).unwrap_or_else(|| lookup_en(key).unwrap_or("")),
            Language::ZhCn => lookup_zh_cn(key).unwrap_or_else(|| lookup_en(key).unwrap_or("")),
            Language::En => lookup_en(key).unwrap_or(""),
        }
    }

    pub fn tf(&self, key: &str, vars: &[(&str, &str)]) -> String {
        let mut out = self.t(key).to_owned();
        for (k, v) in vars {
            out = out.replace(&format!("{{{k}}}"), v);
        }
        out
    }
}

fn lookup_en(key: &str) -> Option<&'static str> {
    Some(match key {
        "app.title" => "GitPushGUI — Universal Fluent Git, Actions & .gitignore Suite",
        "tab.push" => "1. Push & Sync",
        "tab.actions" => "2. GitHub Actions",
        "tab.dashboard" => "3. Multi-Repo",
        "tab.gitignore" => "4. .gitignore",
        "repo.label" => "Repository:",
        "btn.browse" => "Browse...",
        "btn.refresh" => "Refresh",
        "remote.label" => "Remote (origin):",
        "remote.edit" => "Edit URL",
        "remote.copy" => "Copy",
        "remote.save" => "Save URL",
        "remote.save_push" => "Save & Push",
        "remote.cancel" => "Cancel",
        "remote.init_push" => "Init, Commit & Push",
        "remote.link_push" => "Link Remote & Push",
        "remote.private" => "Private (Default)",
        "remote.public" => "Public",
        "health.not_git" => "Not a Git Repo",
        "health.no_remote" => "No Remote Linked",
        "health.auth_req" => "Private / Auth Required",
        "health.not_found" => "Remote Not Found",
        "health.conflict" => "Conflict Risk (Behind & Dirty)",
        "health.connected_priv" => "Private • Connected",
        "health.connected_pub" => "Public • Connected",
        "health.connected" => "Remote Connected",
        "fix.init_git" => "Init Git",
        "fix.create_gh" => "Create on GitHub",
        "fix.login_gh" => "GitHub Login",
        "fix.set_pat" => "Set PAT Token",
        "branch.label" => "Branch:",
        "branch.switch" => "Switch / Create",
        "sc.title" => "Source Control (Click: Diff | Right-Click: Menu)",
        "sc.staged_hdr" => "Staged Changes ({count})",
        "sc.changes_hdr" => "Changes ({count})",
        "sc.clean" => "(Working tree clean)",
        "diff.title" => "Diff Viewer",
        "diff.popout" => "Pop Out Diff",
        "diff.empty" => "(Select a file to inspect syntax-highlighted diff)",
        "ctx.stage" => "Stage File (+)",
        "ctx.unstage" => "Unstage File (-)",
        "ctx.discard" => "Discard Changes...",
        "ctx.ignore_path" => "Add Path to .gitignore",
        "ctx.ignore_ext" => "Add *.{ext} to .gitignore",
        "ctx.open_file" => "Open File",
        "ctx.reveal" => "Reveal in Explorer",
        "confirm.discard.title" => "Discard Changes",
        "confirm.discard.body" => "Discard all local changes to:\n{path}\n\nThis cannot be undone.",
        "commit.label" => "Commit Message:",
        "tag.label" => "Tag (v*):",
        "chk.push_tag" => "Push Tag",
        "chk.auto_ignore" => "Auto .gitignore",
        "btn.smart_sync" => "Smart Auto Sync & Push",
        "btn.conflict_sync" => "Auto Stash -> Pull Rebase -> Pop & Push",
        "btn.pull" => "Pull --rebase",
        "btn.fetch" => "Fetch",
        "btn.stash" => "Stash",
        "btn.stash_pop" => "Stash Pop",
        "btn.undo" => "Undo Commit",
        "btn.force_push" => "Force-Lease",
        "btn.open_gitignore" => ".gitignore",
        "log.label" => "Output Log:",
        "summary.fmt" => "Branch: {branch} | Dirty: {dirty} | Ahead: {ahead} Behind: {behind} | Stash: {stash}",
        "ci.idle" => "CI: Idle",
        "ci.building" => "CI: Building...",
        "ci.passed" => "CI: Passed",
        "ci.failed" => "CI: Failed",
        "env.missing_git" => "Git not detected! Click to auto-install Git + Git LFS:",
        "env.missing_lfs" => "Git LFS not detected. Click to install Git LFS:",
        "env.install_btn" => "Auto Download & Install",
        "lfs.large_warn" => "Large file >95MB detected: {file} ({mb} MB)",
        "lfs.track_btn" => "Track with Git LFS",
        "act.repo_label" => "GitHub Repo: {repo}",
        "act.token_label" => "PAT Token (Windows Keyring):",
        "act.save_token" => "Save PAT",
        "act.clear_token" => "Clear PAT",
        "act.refresh" => "Refresh Runs",
        "act.open_web" => "Open in Browser",
        "act.auto_poll" => "Auto-Poll (15s)",
        "dash.scan" => "Scan All Recent",
        "dash.fetch_all" => "Fetch All Repos",
        "ign.browse_files" => "Browse Files...",
        "ign.browse_folder" => "Browse Folder...",
        "ign.refresh_tree" => "Refresh Tree",
        "ign.show_ignored" => "Show ignored",
        "ign.templates" => "Quick Templates (Click to Add):",
        "ign.save" => "Save .gitignore",
        "ign.untrack" => "Untrack Ignored (Keep Local)",
        "ign.reload" => "Reload",
        "ign.outside_err" => "Selected path is outside the current repository root.",
        _ => return None,
    })
}

fn lookup_zh_tw(key: &str) -> Option<&'static str> {
    Some(match key {
        "app.title" => "GitPushGUI — 通用 Fluent Git、Actions 與 .gitignore 管理工具",
        "tab.push" => "1. 智慧推送",
        "tab.actions" => "2. Actions 狀態",
        "tab.dashboard" => "3. 多專案總覽",
        "tab.gitignore" => "4. .gitignore",
        "repo.label" => "專案路徑：",
        "btn.browse" => "瀏覽...",
        "btn.refresh" => "重新整理",
        "remote.label" => "遠端 (origin)：",
        "remote.edit" => "編輯網址",
        "remote.copy" => "複製",
        "remote.save" => "儲存網址",
        "remote.save_push" => "儲存並推送",
        "remote.cancel" => "取消",
        "remote.init_push" => "初始化並首次推送",
        "remote.link_push" => "連結遠端並推送",
        "remote.private" => "私密 (預設)",
        "remote.public" => "公開",
        "health.not_git" => "尚未初始化 Git",
        "health.no_remote" => "未連結遠端倉庫",
        "health.auth_req" => "私密倉庫 / 需要登入認證",
        "health.not_found" => "找不到遠端倉庫",
        "health.conflict" => "衝突風險（落後且有本地變更）",
        "health.connected_priv" => "私密倉庫 • 已連線",
        "health.connected_pub" => "公開倉庫 • 已連線",
        "health.connected" => "遠端已連線",
        "fix.init_git" => "初始化 Git",
        "fix.create_gh" => "在 GitHub 建立",
        "fix.login_gh" => "登入 GitHub",
        "fix.set_pat" => "設定 PAT 金鑰",
        "branch.label" => "分支：",
        "branch.switch" => "切換 / 建立",
        "sc.title" => "原始檔控制（點選看 Diff｜右鍵開啟選單）",
        "sc.staged_hdr" => "已暫存變更 ({count})",
        "sc.changes_hdr" => "未暫存變更 ({count})",
        "sc.clean" => "（工作目錄乾淨，無變更）",
        "diff.title" => "彩色 Diff 檢視器",
        "diff.popout" => "彈出獨立視窗",
        "diff.empty" => "（點選左側檔案即可檢視紅綠語法高亮 Diff）",
        "ctx.stage" => "暫存檔案 (+)",
        "ctx.unstage" => "取消暫存 (-)",
        "ctx.discard" => "捨棄本地變更...",
        "ctx.ignore_path" => "將此路徑加入 .gitignore",
        "ctx.ignore_ext" => "將 *.{ext} 加入 .gitignore",
        "ctx.open_file" => "開啟檔案",
        "ctx.reveal" => "在檔案總管中顯示",
        "confirm.discard.title" => "確認捨棄變更",
        "confirm.discard.body" => "確定要捨棄以下檔案的本地變更嗎？\n{path}\n\n此操作無法復原。",
        "commit.label" => "Commit 訊息：",
        "tag.label" => "標籤 (v*)：",
        "chk.push_tag" => "推送標籤",
        "chk.auto_ignore" => "套用 .gitignore",
        "btn.smart_sync" => "智慧自動同步並推送",
        "btn.conflict_sync" => "自動暫存 -> Rebase -> 還原並推送",
        "btn.pull" => "Pull --rebase",
        "btn.fetch" => "Fetch 同步",
        "btn.stash" => "暫存 Stash",
        "btn.stash_pop" => "還原 Pop",
        "btn.undo" => "復原上筆提交",
        "btn.force_push" => "安全強推",
        "btn.open_gitignore" => ".gitignore",
        "log.label" => "執行日誌：",
        "summary.fmt" => "分支: {branch} | 變更: {dirty} | 領先: {ahead} 落後: {behind} | 暫存: {stash}",
        "ci.idle" => "CI: 待命",
        "ci.building" => "CI: 建置中...",
        "ci.passed" => "CI: 通過",
        "ci.failed" => "CI: 失敗",
        "env.missing_git" => "未偵測到 Git！點此一鍵自動下載並靜默安裝 Git + LFS：",
        "env.missing_lfs" => "未偵測到 Git LFS，點此一鍵安裝：",
        "env.install_btn" => "自動下載並安裝",
        "lfs.large_warn" => "偵測到超過 95MB 大檔：{file} ({mb} MB)",
        "lfs.track_btn" => "以 Git LFS 追蹤",
        "act.repo_label" => "GitHub 倉庫：{repo}",
        "act.token_label" => "PAT 金鑰（Windows 認證管理員）：",
        "act.save_token" => "安全儲存 PAT",
        "act.clear_token" => "清除 PAT",
        "act.refresh" => "重新整理執行紀錄",
        "act.open_web" => "在瀏覽器開啟",
        "act.auto_poll" => "每 15 秒自動輪詢",
        "dash.scan" => "掃描所有最近專案",
        "dash.fetch_all" => "全部專案 Fetch",
        "ign.browse_files" => "選取檔案...",
        "ign.browse_folder" => "選取資料夾...",
        "ign.refresh_tree" => "重新掃描",
        "ign.show_ignored" => "顯示已忽略項目",
        "ign.templates" => "快速套用基礎範本（點擊附加）：",
        "ign.save" => "儲存 .gitignore",
        "ign.untrack" => "解除已追蹤快取（保留本機檔）",
        "ign.reload" => "重新載入",
        "ign.outside_err" => "所選路徑位於目前 Git 倉庫根目錄之外。",
        _ => return None,
    })
}

fn lookup_zh_cn(key: &str) -> Option<&'static str> {
    Some(match key {
        "app.title" => "GitPushGUI — 通用 Fluent Git、Actions 与 .gitignore 管理工具",
        "tab.push" => "1. 智能推送",
        "tab.actions" => "2. Actions 状态",
        "tab.dashboard" => "3. 多项目总览",
        "tab.gitignore" => "4. .gitignore",
        "repo.label" => "项目路径：",
        "btn.browse" => "浏览...",
        "btn.refresh" => "刷新",
        "remote.label" => "远端 (origin)：",
        "remote.edit" => "编辑网址",
        "remote.copy" => "复制",
        "remote.save" => "保存网址",
        "remote.save_push" => "保存并推送",
        "remote.cancel" => "取消",
        "remote.init_push" => "初始化并首次推送",
        "remote.link_push" => "关联远端并推送",
        "remote.private" => "私有 (默认)",
        "remote.public" => "公开",
        "health.not_git" => "尚未初始化 Git",
        "health.no_remote" => "未关联远端仓库",
        "health.auth_req" => "私有仓库 / 需要登录认证",
        "health.not_found" => "找不到远端仓库",
        "health.conflict" => "冲突风险（落后且有本地变更）",
        "health.connected_priv" => "私有仓库 • 已连接",
        "health.connected_pub" => "公开仓库 • 已连接",
        "health.connected" => "远端已连接",
        "fix.init_git" => "初始化 Git",
        "fix.create_gh" => "在 GitHub 创建",
        "fix.login_gh" => "登录 GitHub",
        "fix.set_pat" => "设置 PAT 密钥",
        "branch.label" => "分支：",
        "branch.switch" => "切换 / 创建",
        "sc.title" => "源代码管理（点击看 Diff｜右键菜单）",
        "sc.staged_hdr" => "已暂存更改 ({count})",
        "sc.changes_hdr" => "未暂存更改 ({count})",
        "sc.clean" => "（工作目录干净，无变更）",
        "diff.title" => "彩色 Diff 查看器",
        "diff.popout" => "弹出独立窗口",
        "diff.empty" => "（点击左侧文件查看红绿语法高亮 Diff）",
        "ctx.stage" => "暂存文件 (+)",
        "ctx.unstage" => "取消暂存 (-)",
        "ctx.discard" => "放弃本地更改...",
        "ctx.ignore_path" => "将此路径加入 .gitignore",
        "ctx.ignore_ext" => "将 *.{ext} 加入 .gitignore",
        "ctx.open_file" => "打开文件",
        "ctx.reveal" => "在资源管理器中显示",
        "confirm.discard.title" => "确认放弃更改",
        "confirm.discard.body" => "确定要放弃以下文件的本地更改吗？\n{path}\n\n此操作无法撤销。",
        "commit.label" => "提交信息：",
        "tag.label" => "标签 (v*)：",
        "chk.push_tag" => "推送标签",
        "chk.auto_ignore" => "应用 .gitignore",
        "btn.smart_sync" => "智能自动同步并推送",
        "btn.conflict_sync" => "自动暂存 -> Rebase -> 恢复并推送",
        "btn.pull" => "Pull --rebase",
        "btn.fetch" => "Fetch 拉取",
        "btn.stash" => "暂存 Stash",
        "btn.stash_pop" => "恢复 Pop",
        "btn.undo" => "撤销上次提交",
        "btn.force_push" => "安全强推",
        "btn.open_gitignore" => ".gitignore",
        "log.label" => "输出日志：",
        "summary.fmt" => "分支: {branch} | 变更: {dirty} | 领先: {ahead} 落后: {behind} | 暂存: {stash}",
        "ci.idle" => "CI: 待命",
        "ci.building" => "CI: 构建中...",
        "ci.passed" => "CI: 通过",
        "ci.failed" => "CI: 失败",
        "env.missing_git" => "未检测到 Git！点击一键自动下载并静默安装 Git + LFS：",
        "env.missing_lfs" => "未检测到 Git LFS，点击一键安装：",
        "env.install_btn" => "自动下载并安装",
        "lfs.large_warn" => "检测到超过 95MB 大文件：{file} ({mb} MB)",
        "lfs.track_btn" => "使用 Git LFS 跟踪",
        "act.repo_label" => "GitHub 仓库：{repo}",
        "act.token_label" => "PAT 密钥（Windows 凭据管理器）：",
        "act.save_token" => "安全保存 PAT",
        "act.clear_token" => "清除 PAT",
        "act.refresh" => "刷新运行记录",
        "act.open_web" => "在浏览器打开",
        "act.auto_poll" => "每 15 秒自动轮询",
        "dash.scan" => "扫描所有最近项目",
        "dash.fetch_all" => "全部项目 Fetch",
        "ign.browse_files" => "选择文件...",
        "ign.browse_folder" => "选择文件夹...",
        "ign.refresh_tree" => "重新扫描",
        "ign.show_ignored" => "显示已忽略项",
        "ign.templates" => "快速应用基础模板（点击追加）：",
        "ign.save" => "保存 .gitignore",
        "ign.untrack" => "取消跟踪缓存（保留本地文件）",
        "ign.reload" => "重新加载",
        "ign.outside_err" => "所选路径位于当前 Git 仓库根目录之外。",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn i18n_interpolation_and_all_languages_work() {
        let mut i18n = I18n::new(Some("zh-TW"));
        assert_eq!(i18n.language(), Language::ZhTw);
        let s = i18n.tf("sc.staged_hdr", &[("count", "3")]);
        assert!(s.contains('3'));
        i18n.set_language(Language::ZhCn);
        assert_eq!(i18n.t("btn.refresh"), "刷新");
        i18n.set_language(Language::En);
        assert_eq!(i18n.t("btn.refresh"), "Refresh");
    }
}
