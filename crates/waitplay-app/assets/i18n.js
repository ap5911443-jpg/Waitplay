/* Vibe Play page i18n: one small layer shared by the settings page and the widget page.
   The language table lives at the bottom (one row per string: English, Simplified Chinese, Traditional Chinese). English is the key, so
   a string that has no row simply stays English, string by string. The pages keep their plain English text; this layer translates what
   is on screen (text nodes and a few attributes) and keeps doing so as the pages change it, so the page code and the app's own
   sentences ("Claude Code is working") are translated the same way. A text with a variable part is a template: {0}, {1} stand for the
   parts, and an already formatted sentence is matched back to its template (the same rule as `waitplay_core::i18n::localize`).
   The languages, and "System" resolving to one of them, are Open Island's (`LanguageManager.AppLanguage`).
   Portions ported from Open Island (https://github.com/Octane0411/open-vibe-island), Copyright (C) Octane0411 and contributors, GPL-3.0. */
(function (root) {
  "use strict";
  const ROWS = [
    ["Disable Automation", "关闭自动化", "關閉自動化"],
    ["Enable Automation", "开启自动化", "開啟自動化"],
    ["AI Agents", "AI 代理", "AI 代理"],
    ["No agents detected", "未检测到代理", "未偵測到代理"],
    ["{0} — working", "{0} — 工作中", "{0} — 工作中"],
    ["{0} — needs you", "{0} — 需要你", "{0} — 需要你"],
    ["Open {0} Now", "立即打开 {0}", "立即開啟 {0}"],
    ["Entertainment: {0}", "娱乐：{0}", "娛樂：{0}"],
    ["Show Floating Widget", "显示悬浮窗", "顯示浮動視窗"],
    ["Account…", "账户…", "帳號…"],
    ["Settings…", "设置…", "設定…"],
    ["Quit Vibe Play", "退出 Vibe Play", "結束 Vibe Play"],
    ["Paused", "已暂停", "已暫停"],
    ["Automation is off", "自动化已关闭", "自動化已關閉"],
    ["Needs attention", "需要处理", "需要處理"],
    ["Local bridge is not running", "本地桥接未运行", "本機橋接未執行"],
    ["Idle", "空闲", "閒置"],
    ["Waiting for an agent", "等待代理", "等待代理"],
    ["{0} agents working", "{0} 个代理正在工作", "{0} 個代理正在工作"],
    ["{0} is working", "{0} 正在工作", "{0} 正在工作"],
    ["{0} needs you", "{0} 需要你", "{0} 需要你"],
    ["Entertainment open", "娱乐已打开", "娛樂已開啟"],
    ["{0} and {1}", "{0} 和 {1}", "{0} 和 {1}"],
    ["{0} and {1} more", "{0} 和另外 {1} 个", "{0} 和另外 {1} 個"],
    ["Sign in to continue", "登录后继续", "登入後繼續"],
    ["Open Vibe Play and sign in", "打开 Vibe Play 并登录", "開啟 Vibe Play 並登入"],
    ["Vibe Play Settings", "Vibe Play 设置", "Vibe Play 設定"],
    ["Settings", "设置", "設定"],
    ["Account", "账户", "帳號"],
    ["Plans & Billing", "套餐与账单", "方案與帳單"],
    ["General", "通用", "通用"],
    ["Sessions", "会话", "工作階段"],
    ["Entertainment", "娱乐", "娛樂"],
    ["Widget", "悬浮窗", "浮動視窗"],
    ["Sounds & Alerts", "声音与提醒", "聲音與提醒"],
    ["Insights", "数据洞察", "數據洞察"],
    ["Usage", "用量", "用量"],
    ["Shortcuts", "快捷键", "快捷鍵"],
    ["Permissions", "权限", "權限"],
    ["About", "关于", "關於"],
    ["Problems", "问题", "問題"],
    ["Automation", "自动化", "自動化"],
    ["Open entertainment when your AI agent starts working.", "当 AI 代理开始工作时，自动打开娱乐内容。", "當 AI 代理開始工作時，自動開啟娛樂內容。"],
    ["Launch at login", "登录时打开", "登入時開啟"],
    ["Start automation automatically", "自动开启自动化", "自動開啟自動化"],
    ["Turn automation on whenever Vibe Play starts.", "每次 Vibe Play 启动时开启自动化。", "每次 Vibe Play 啟動時開啟自動化。"],
    ["Show floating widget", "显示悬浮窗", "顯示浮動視窗"],
    ["Show Dock icon", "在 Dock 中显示图标", "在 Dock 中顯示圖示"],
    ["Vibe Play normally lives in the menu bar.", "Vibe Play 通常只在菜单栏中运行。", "Vibe Play 通常只在選單列中執行。"],
    ["Appearance", "外观", "外觀"],
    ["System", "跟随系统", "跟隨系統"],
    ["Light", "浅色", "淺色"],
    ["Dark", "深色", "深色"],
    ["Language", "语言", "語言"],
    ["The language of the settings, the widget and the menu.", "设置、悬浮窗和菜单所使用的语言。", "設定、浮動視窗和選單所使用的語言。"],
    ["Follow system", "跟随系统", "跟隨系統"],
    ["Signed in", "已登录", "已登入"],
    ["Manage…", "管理…", "管理…"],
    ["Sign in…", "登录…", "登入…"],
    ["Accounts are not available in this build.", "此版本不支持账户。", "此版本不支援帳號。"],
    ["Sign in to Vibe Play.", "登录 Vibe Play。", "登入 Vibe Play。"],
    ["Idle. Waiting for an agent.", "空闲。正在等待代理。", "空閒。正在等待代理。"],
    ["An agent is working.", "有代理正在工作。", "有代理正在工作。"],
    ["Entertainment is open.", "娱乐已打开。", "娛樂已開啟。"],
    ["Automation is paused.", "自动化已暂停。", "自動化已暫停。"],
    ["Needs attention.", "需要处理。", "需要處理。"],
    ["{0} (turned off)", "{0}（已关闭）", "{0}（已關閉）"],
    ["Signing out…", "正在退出登录…", "正在登出…"],
    ["Sign in in the window that opened. This updates by itself.", "请在打开的窗口中登录。此处会自动更新。", "請在開啟的視窗中登入。此處會自動更新。"],
    ["Sign in in the window that opened, then choose “I’m signed in”.", "请在打开的窗口中登录，然后选择“我已登录”。", "請在開啟的視窗中登入，然後選擇“我已登入”。"],
    ["Not signed in", "未登录", "未登入"],
    ["Log out", "退出登录", "登出"],
    ["Log in", "登录", "登入"],
    ["I’m signed in", "我已登录", "我已登入"],
    ["Preferred platform", "首选平台", "首選平台"],
    ["When the agent finishes", "代理完成时", "代理完成時"],
    ["Hide", "隐藏", "隱藏"],
    ["Close", "关闭", "關閉"],
    ["Close frees memory.", "关闭可释放内存。", "關閉可釋放記憶體。"],
    ["Hide keeps the page ready.", "隐藏可让页面保持就绪。", "隱藏可讓頁面保持就緒。"],
    ["Open now", "立即打开", "立即開啟"],
    ["Platforms", "平台", "平台"],
    ["Log in once; you stay signed in between launches. Your logins stay on this {0}.", "登录一次即可，之后启动仍保持登录。你的登录信息只保存在这台{0}上。", "登入一次即可，之後啟動仍保持登入。你的登入資訊只儲存在這台{0}上。"],
    ["PC", "电脑", "電腦"],
    ["Mac", "Mac", "Mac"],
    ["computer", "电脑", "電腦"],
    ["Open entertainment now", "立即打开娱乐内容", "立即開啟娛樂內容"],
    ["Install hooks", "安装 Hooks", "安裝 Hooks"],
    ["Remove", "移除", "移除"],
    ["Configured", "已配置", "已配置"],
    ["Not configured", "未配置", "未配置"],
    ["Manual setup", "手动设置", "手動設定"],
    ["Error", "错误", "錯誤"],
    ["Detected", "已检测到", "已偵測到"],
    ["Not detected", "未检测到", "未偵測到"],
    ["Working", "工作中", "工作中"],
    ["Waiting", "等待中", "等待中"],
    ["Unknown", "未知", "未知"],
    ["No agents found yet.", "尚未发现代理。", "尚未發現代理。"],
    ["Local bridge connected", "本地桥接已连接", "本機橋接已連線"],
    ["Show log file in Finder", "在 Finder 中显示日志文件", "在 Finder 中顯示日誌檔案"],
    ["Show log file in Explorer", "在资源管理器中显示日志文件", "在資源管理器中顯示日誌檔案"],
    ["Hooks installed in {0}", "已在 {0} 中安装 Hooks", "已在 {0} 中安裝 Hooks"],
    ["Hooks are not installed yet.", "尚未安装 Hooks。", "尚未安裝 Hooks。"],
    ["{0} was not found on this {1}.", "在这台{1}上未找到 {0}。", "在這台{1}上未找到 {0}。"],
    ["The hooks point to an old Vibe Play location. Install to update them.", "这些 Hooks 指向旧的 Vibe Play 位置。请安装以更新。", "這些 Hooks 指向舊的 Vibe Play 位置。請安裝以更新。"],
    ["The hooks point to an old Vibe Play location. Connect to update them.", "这些 Hooks 指向旧的 Vibe Play 位置。请连接以更新。", "這些 Hooks 指向舊的 Vibe Play 位置。請連線以更新。"],
    ["Vibe Play watches this agent while automation is on.", "自动化开启时，Vibe Play 会监视此代理。", "自動化開啟時，Vibe Play 會監視此代理。"],
    ["The watcher is off.", "监视器已关闭。", "監視器已關閉。"],
    ["Connect it by adding hook commands.", "请通过添加 hook 命令来连接。", "請透過新增 hook 命令來連線。"],
    ["Connected through {0}. Restart the agent if it is already running.", "已通过 {0} 连接。如果代理已在运行，请重启它。", "已透過 {0} 連線。如果代理已在執行，請重新啟動它。"],
    ["Connected through {0}. Approve and deny from the island.", "已通过 {0} 连接。可在岛上批准或拒绝。", "已透過 {0} 連線。可在島上批准或拒絕。"],
    ["Connected through {0}. Hermes asks you once to approve the new hooks.", "已通过 {0} 连接。Hermes 会请你确认一次新的 Hooks。", "已透過 {0} 連線。Hermes 會請你確認一次新的 Hooks。"],
    ["Connected through {0}. CodeBuddy may ask you to review the new hooks in its /hooks panel.", "已通过 {0} 连接。CodeBuddy 可能会请你在它的 /hooks 面板中查看新的 Hooks。", "已透過 {0} 連線。CodeBuddy 可能會請你在它的 /hooks 面板中檢視新的 Hooks。"],
    ["Connected through {0}. Restart Pi to load it.", "已通过 {0} 连接。请重启 Pi 以加载。", "已透過 {0} 連線。請重新啟動 Pi 以載入。"],
    ["Not connected yet. Connect writes Vibe Play's hooks into {0}.", "尚未连接。点击“连接”会把 Vibe Play 的 Hooks 写入 {0}。", "尚未連線。點擊“連線”會把 Vibe Play 的 Hooks 寫入 {0}。"],
    ["The local bridge is not running, so agent activity cannot be seen.", "本地桥接未运行，因此无法看到代理活动。", "本地橋接未執行，因此無法看到代理活動。"],
    ["Vibe Play starts it automatically; if this stays, restart Vibe Play.", "Vibe Play 会自动启动它；如果一直如此，请重启 Vibe Play。", "Vibe Play 會自動啟動它；如果一直如此，請重新啟動 Vibe Play。"],
    ["Claude Code is installed but Vibe Play's hooks are not set up.", "已安装 Claude Code，但尚未设置 Vibe Play 的 Hooks。", "已安裝 Claude Code，但尚未設定 Vibe Play 的 Hooks。"],
    ["Open AI Agents and choose Install Hooks.", "请打开“AI 代理”并选择“安装 Hooks”。", "請開啟“AI 代理”並選擇“安裝 Hooks”。"],
    ["See the log file for details.", "详情请查看日志文件。", "詳情請檢視日誌檔案。"],
    ["The shortcut for \"{0}\" is not active.", "“{0}”的快捷键未生效。", "“{0}”的快捷鍵未生效。"],
    ["Enable/Disable automation", "开启/关闭自动化", "開啟/關閉自動化"],
    ["Show/Hide widget", "显示/隐藏悬浮窗", "顯示/隱藏浮動視窗"],
    ["The tray icon could not be created.", "无法创建托盘图标。", "無法建立托盤圖示。"],
    ["The floating widget could not be created.", "无法创建悬浮窗。", "無法建立浮動視窗。"],
    ["The settings window could not be opened.", "无法打开设置窗口。", "無法開啟設定視窗。"],
    ["The entertainment window could not be started.", "无法启动娱乐窗口。", "無法啟動娛樂視窗。"],
    ["That sound could not be used.", "无法使用该声音。", "無法使用該聲音。"],
    ["Choose a WAV file smaller than 5 MB.", "请选择小于 5 MB 的 WAV 文件。", "請選擇小於 5 MB 的 WAV 檔案。"],
    ["Launch at login could not be changed.", "无法更改“登录时打开”。", "無法更改“登入時開啟”。"],
    ["Settings could not be saved, so they will be lost on quit.", "设置未能保存，退出后将会丢失。", "設定未能儲存，退出後將會丟失。"],
    ["Could not connect Claude Code's usage numbers.", "无法连接 Claude Code 的用量数据。", "無法連線 Claude Code 的用量資料。"],
    ["Could not connect {0}.", "无法连接 {0}。", "無法連線 {0}。"],
    ["Could not disconnect {0}.", "无法断开 {0}。", "無法斷開 {0}。"],
    ["Automatic update checks arrive in a later release. New versions are published on the website.", "自动检查更新将在后续版本中提供。新版本会发布在网站上。", "自動檢查更新將在後續版本中提供。新版本會發布在網站上。"],
    ["Notch", "刘海", "劉海"],
    ["Top right", "右上角", "右上角"],
    ["Bottom right", "右下角", "右下角"],
    ["Bottom left", "左下角", "左下角"],
    ["Animation style", "动画风格", "動畫風格"],
    ["Subtle", "柔和", "柔和"],
    ["Playful", "活泼", "活潑"],
    ["Enable widget", "启用悬浮窗", "啟用浮動視窗"],
    ["Show a small status pill above other windows.", "在其他窗口上方显示一个小型状态胶囊。", "在其他視窗上方顯示一個小型狀態膠囊。"],
    ["Widget position", "悬浮窗位置", "浮動視窗位置"],
    ["Position", "位置", "位置"],
    ["Compact", "紧凑", "緊湊"],
    ["A smaller pill with just the status.", "更小的胶囊，只显示状态。", "更小的膠囊，只顯示狀態。"],
    ["Show status text", "显示状态文字", "顯示狀態文字"],
    ["Companion", "伙伴", "夥伴"],
    ["Show the animated companion", "显示动画伙伴", "顯示動畫夥伴"],
    ["A small character in the island that wakes up, works, celebrates and sleeps with your agents.", "岛上的小角色，会随你的代理一起醒来、工作、庆祝和睡觉。", "島上的小角色，會隨你的代理一起醒來、工作、慶祝和睡覺。"],
    ["Idle animations", "空闲动画", "空閒動畫"],
    ["Floating, blinking and napping while nothing is running.", "没有任务运行时会漂浮、眨眼和打盹。", "沒有任務執行時會漂浮、眨眼和打盹。"],
    ["Eyes follow the pointer", "眼睛跟随指针", "眼睛跟隨指標"],
    ["Only while the pointer is over the island.", "仅当指针位于岛上时。", "僅當指標位於島上時。"],
    ["Reduce motion", "减少动态效果", "減少動態效果"],
    ["Show the companion without movement. The system setting is always respected.", "让伙伴静止显示。始终遵循系统设置。", "讓夥伴靜止顯示。始終遵循系統設定。"],
    ["Display", "显示器", "顯示器"],
    ["Show on display", "显示在", "顯示在"],
    ["Where the widget appears. If that display is unplugged it moves to another one until it comes back.", "悬浮窗出现的位置。如果该显示器被拔出，它会暂时移到另一个显示器，接回后自动恢复。", "浮動視窗出現的位置。如果該顯示器被拔除，它會暫時移到另一個顯示器，接回後自動恢復。"],
    ["Automatic", "自动", "自動"],
    ["Main display", "主显示器", "主顯示器"],
    ["Display with the pointer", "鼠标所在的显示器", "滑鼠所在的顯示器"],
    ["Display of the active window", "活动窗口所在的显示器", "活動視窗所在的顯示器"],
    ["Built-in notch", "内置刘海屏", "內建瀏海螢幕"],
    ["Unavailable", "不可用", "不可用"],
    ["Automatic uses the display with the camera notch, otherwise the main display.", "“自动”会使用带摄像头刘海的显示器，否则使用主显示器。", "“自動”會使用帶鏡頭劉海的顯示器，否則使用主顯示器。"],
    ["Waiting for you", "等你处理", "等你處理"],
    ["Completed", "已完成", "已完成"],
    ["Stopped", "已停止", "已停止"],
    ["No active sessions", "没有活跃会话", "沒有活躍工作階段"],
    ["1 active session", "1 个活跃会话", "1 個活躍工作階段"],
    ["{0} active sessions", "{0} 个活跃会话", "{0} 個活躍工作階段"],
    ["No AI coding sessions right now. They appear here as soon as an agent starts working.", "当前没有 AI 编程会话。代理一开始工作，它们就会显示在这里。", "目前沒有 AI 程式設計工作階段。代理一開始工作，它們就會顯示在這裡。"],
    ["Terminal: {0}", "终端：{0}", "終端機：{0}"],
    ["Finished sessions are listed here.", "已结束的会话会列在这里。", "已結束的工作階段會列在這裡。"],
    ["Recent", "最近", "最近"],
    ["Each session is tracked on its own. One finishing never ends another, and the shared entertainment window stays open until the last one is done.", "每个会话都会单独跟踪。一个会话结束不会影响其他会话，共享的娱乐窗口会保持打开，直到最后一个会话完成。", "每個工作階段都會單獨跟蹤。一個工作階段結束不會影響其他工作階段，共享的娛樂視窗會保持開啟，直到最後一個工作階段完成。"],
    ["Gentle success tone", "柔和成功音", "柔和成功音"],
    ["Soft notification", "轻柔通知音", "輕柔通知音"],
    ["Minimal digital chime", "极简数码铃声", "極簡數位鈴聲"],
    ["Retro computer", "复古电脑音", "復古電腦音"],
    ["Futuristic completion", "未来感完成音", "未來感完成音"],
    ["Classic Mac alert", "经典 Mac 提示音", "經典 Mac 提示音"],
    ["Classic alert", "经典提示音", "經典提示音"],
    ["An agent finishes", "代理完成时", "代理完成時"],
    ["Several finishing together play once.", "多个代理同时完成时只播放一次。", "多個代理同時完成時只播放一次。"],
    ["Every agent has finished", "所有代理都已完成", "所有代理都已完成"],
    ["Replaces the finish sound for the last one.", "取代最后一个代理的完成音效。", "取代最後一個代理的完成音效。"],
    ["An agent starts", "代理开始时", "代理開始時"],
    ["An agent hits an error", "代理出错时", "代理出錯時"],
    ["Entertainment opens", "娱乐窗口打开时", "娛樂視窗開啟時"],
    ["Notification duration", "通知显示时长", "通知顯示時長"],
    ["{0} s", "{0} 秒", "{0} 秒"],
    ["Volume", "音量", "音量"],
    ["Sound", "声音", "聲音"],
    ["Choose file…", "选择文件…", "選擇檔案…"],
    ["Preview", "试听", "試聽"],
    ["Restore defaults", "恢复默认", "恢復預設"],
    ["Your sound", "你的声音", "你的聲音"],
    ["Your file: {0}", "你的文件：{0}", "你的檔案：{0}"],
    ["Use your own WAV, AIFF, CAF, MP3 or M4A file (up to 5 MB).", "使用你自己的 WAV、AIFF、CAF、MP3 或 M4A 文件（最大 5 MB）。", "使用你自己的 WAV、AIFF、CAF、MP3 或 M4A 檔案（最大 5 MB）。"],
    ["Use your own sound: a WAV file, up to 5 MB, on Windows.", "使用你自己的声音：WAV 文件，最大 5 MB（Windows）。", "使用你自己的聲音：WAV 檔案，最大 5 MB（Windows）。"],
    ["Notifications", "通知", "通知"],
    ["Show notifications", "显示通知", "顯示通知"],
    ["Short messages under the island when agents start, finish or fail.", "代理开始、完成或失败时，在岛下方显示简短消息。", "代理開始、完成或失敗時，在島下方顯示簡短訊息。"],
    ["Approve from the island", "在岛上审批", "在島上審批"],
    ["When Claude Code asks permission, answer Allow or Deny in the island; when it asks a question or wants a plan approved, pick the answer there. Choose Ask in terminal to use its own prompt. Reconnect Claude Code in AI Agents once to turn this on.", "当 Claude Code 请求权限时，可直接在岛上选择允许或拒绝；当它提出问题或需要批准计划时，也可在岛上选择答案。选择“在终端中询问”可使用它自己的提示。请在“AI 代理”中重新连接一次 Claude Code 以启用此功能。", "當 Claude Code 請求權限時，可直接在島上選擇允許或拒絕；當它提出問題或需要批准計劃時，也可在島上選擇答案。選擇“在終端機中詢問”可使用它自己的提示。請在“AI 代理”中重新連線一次 Claude Code 以啟用此功能。"],
    ["Stay on screen for", "停留时长", "停留時長"],
    ["Sounds", "声音", "聲音"],
    ["Mute all sounds", "全部静音", "全部靜音"],
    ["Nothing plays while this is on. You can also mute from the island.", "开启后不会播放任何声音。你也可以在岛上静音。", "開啟後不會播放任何聲音。你也可以在島上靜音。"],
    ["Back to the gentle tone, 70% volume and finish-only sounds.", "恢复为柔和音、70% 音量，且仅在完成时播放声音。", "恢復為柔和音、70% 音量，且僅在完成時播放聲音。"],
    ["Play a sound when", "在以下情况播放声音", "在以下情況播放聲音"],
    ["Period", "时段", "時段"],
    ["Today", "今天", "今天"],
    ["7 days", "7 天", "7 天"],
    ["30 days", "30 天", "30 天"],
    ["All time", "全部时间", "全部時間"],
    ["Nothing recorded in this period.", "此时段内没有记录。", "此時段內沒有記錄。"],
    ["No sessions recorded for this period yet. They appear here after an agent finishes a task.", "此时段暂无会话记录。代理完成任务后会显示在这里。", "此時段暫無工作階段記錄。代理完成任務後會顯示在這裡。"],
    ["Timings only, stored on this {0}. No prompts, code or terminal text are ever recorded.", "仅记录时间，保存在这台{0}上。绝不会记录提示词、代码或终端文本。", "僅記錄時間，儲存在這台{0}上。絕不會記錄提示詞、程式碼或終端機文字。"],
    ["Coding", "编程", "程式設計"],
    ["Active time", "活跃时长", "活躍時長"],
    ["Average session", "平均会话时长", "平均工作階段時長"],
    ["Longest session", "最长会话", "最長工作階段"],
    ["Working and waiting per day", "每日工作与等待时间", "每日工作與等待時間"],
    ["Sessions per day", "每日会话数", "每日工作階段數"],
    ["Agents", "代理", "代理"],
    ["Time open", "打开时长", "開啟時長"],
    ["Automatic launches", "自动启动次数", "自動啟動次數"],
    ["Most used", "最常用", "最常用"],
    ["Average visit", "平均停留时长", "平均停留時長"],
    ["With an agent working", "代理工作期间", "代理工作期間"],
    ["Launches", "启动次数", "啟動次數"],
    ["{0} time", "{0} 次", "{0} 次"],
    ["{0} times", "{0} 次", "{0} 次"],
    ["{0}: working {1}, waiting {2}", "{0}：工作 {1}，等待 {2}", "{0}：工作 {1}，等待 {2}"],
    ["{0}: {1} sessions", "{0}：{1} 个会话", "{0}：{1} 個工作階段"],
    ["5-hour window", "5 小时窗口", "5 小時視窗"],
    ["7-day window", "7 天窗口", "7 天視窗"],
    ["just now", "刚刚", "剛剛"],
    ["{0} min ago", "{0} 分钟前", "{0} 分鐘前"],
    ["{0} h ago", "{0} 小时前", "{0} 小時前"],
    ["{0} d ago", "{0} 天前", "{0} 天前"],
    ["{0} s ago", "{0} 秒前", "{0} 秒前"],
    ["Updated {0}", "更新于 {0}", "更新於 {0}"],
    ["saved reading", "已保存的读数", "已儲存的讀數"],
    ["Not available", "不可用", "不可用"],
    ["Repair", "修复", "修復"],
    ["Enable", "启用", "啟用"],
    ["Reset since the last reading", "自上次读取后已重置", "自上次讀取後已重置"],
    ["{0}% used", "已用 {0}%", "已用 {0}%"],
    ["resets in {0}", "{0} 后重置", "{0} 後重置"],
    ["Not reported", "未报告", "未報告"],
    ["Read from files on this {0}, nothing is sent anywhere.", "读取自这台{0}上的文件，不会向任何地方发送数据。", "讀取自這台{0}上的檔案，不會向任何地方傳送資料。"],
    ["Read from files on this {0}, nothing is sent anywhere. Checked {1}.", "读取自这台{0}上的文件，不会向任何地方发送数据。检查于 {1}。", "讀取自這台{0}上的檔案，不會向任何地方傳送資料。檢查於 {1}。"],
    ["Refresh", "刷新", "重新整理"],
    ["Claude Code reports its limits through its status line, and only for Claude.ai Pro and Max plans. Vibe Play adds its status line only when you have none and never replaces yours. Codex limits come from its local session logs. Numbers are the last ones the agent reported.", "Claude Code 通过状态栏报告其用量限制，且仅限 Claude.ai Pro 和 Max 套餐。Vibe Play 只会在你没有状态栏时添加自己的，绝不会替换你的。Codex 的限制来自其本地会话日志。显示的是代理最后一次报告的数字。", "Claude Code 透過狀態列報告其用量限制，且僅限 Claude.ai Pro 和 Max 方案。Vibe Play 只會在你沒有狀態列時新增自己的，絕不會替換你的。Codex 的限制來自其本地工作階段日誌。顯示的是代理最後一次報告的數字。"],
    ["Claude Code already uses a status line of your own ({0}). Vibe Play does not replace it, so it cannot see the limits.", "Claude Code 已在使用你自己的状态栏（{0}）。Vibe Play 不会替换它，因此无法看到用量限制。", "Claude Code 已在使用你自己的狀態列（{0}）。Vibe Play 不會替換它，因此無法看到用量限制。"],
    ["Claude Code's settings could not be read: {0}", "无法读取 Claude Code 的设置：{0}", "無法讀取 Claude Code 的設定：{0}"],
    ["Not connected yet. Enable it so Claude Code reports its limits to Vibe Play.", "尚未连接。请启用，让 Claude Code 向 Vibe Play 报告其用量限制。", "尚未連線。請啟用，讓 Claude Code 向 Vibe Play 報告其用量限制。"],
    ["The connection points to an old Vibe Play location. Repair it to read the limits.", "该连接指向旧的 Vibe Play 位置。请修复它以读取用量限制。", "該連線指向舊的 Vibe Play 位置。請修復它以讀取用量限制。"],
    ["Waiting for Claude Code. It reports limits after its next reply, only on Claude.ai Pro and Max plans. Restart sessions that were already open.", "正在等待 Claude Code。它会在下一次回复后报告用量限制，且仅限 Claude.ai Pro 和 Max 套餐。请重启已经打开的会话。", "正在等待 Claude Code。它會在下一次回覆後報告用量限制，且僅限 Claude.ai Pro 和 Max 方案。請重新啟動已經開啟的工作階段。"],
    ["These are the last numbers seen. Your own status line stops them from updating.", "这是最后一次看到的数字。你自己的状态栏使它们无法更新。", "這是最後一次看到的數字。你自己的狀態列使它們無法更新。"],
    ["These are the last numbers seen. Enable the connection to keep them current.", "这是最后一次看到的数字。启用连接即可保持更新。", "這是最後一次看到的數字。啟用連線即可保持更新。"],
    ["Codex has not recorded its limits yet. It does after a reply, when signed in with a ChatGPT plan.", "Codex 尚未记录其用量限制。使用 ChatGPT 套餐登录后，它会在回复之后记录。", "Codex 尚未記錄其用量限制。使用 ChatGPT 方案登入後，它會在回覆之後記錄。"],
    ["Record", "录制", "錄製"],
    ["Reset to default", "恢复默认", "恢復預設"],
    ["Press shortcut…", "请按下快捷键…", "請按下快捷鍵…"],
    ["Press shortcut", "请按下快捷键", "請按下快捷鍵"],
    ["Shortcut {0}", "快捷键 {0}", "快捷鍵 {0}"],
    ["Cancel", "取消", "取消"],
    ["Couldn’t register: {0}", "无法注册：{0}", "無法註冊：{0}"],
    ["Shortcuts need Control, Option or Command plus another key. Press Esc to cancel recording.", "快捷键需要 Control、Option 或 Command 加上另一个按键。按 Esc 可取消录制。", "快捷鍵需要 Control、Option 或 Command 加上另一個按鍵。按 Esc 可取消錄製。"],
    ["Shortcuts need Ctrl, Alt or the Windows key plus another key. Press Esc to cancel recording.", "快捷键需要 Ctrl、Alt 或 Windows 键加上另一个按键。按 Esc 可取消录制。", "快捷鍵需要 Ctrl、Alt 或 Windows 鍵加上另一個按鍵。按 Esc 可取消錄製。"],
    ["Granted ✓", "已授权 ✓", "已授權 ✓"],
    ["Not required", "无需授权", "無需授權"],
    ["Not granted", "未授权", "未授權"],
    ["Open System Settings…", "打开系统设置…", "開啟系統設定…"],
    ["Without this, {0}", "没有此权限，{0}", "沒有此權限，{0}"],
    ["Affects: {0}", "影响：{0}", "影響：{0}"],
    ["Vibe Play asks only for what it needs.", "Vibe Play 只会请求它需要的权限。", "Vibe Play 只會請求它需要的權限。"],
    ["Login Items", "登录项", "登入項"],
    ["Lets Vibe Play start by itself when you sign in to your Mac.", "让 Vibe Play 在你登录 Mac 时自动启动。", "讓 Vibe Play 在你登入 Mac 時自動啟動。"],
    ["Launch at login. If you switch Vibe Play off under Login Items in System Settings, it will not start automatically.", "登录时打开。如果你在“系统设置”的“登录项”中关闭 Vibe Play，它将不会自动启动。", "登入時開啟。如果你在“系統設定”的“登入項”中關閉 Vibe Play，它將不會自動啟動。"],
    ["Accessibility", "辅助功能", "輔助使用"],
    ["Vibe Play does not read your keystrokes or control other apps, so it does not ask for this.", "Vibe Play 不会读取你的按键或控制其他应用，因此不会请求此权限。", "Vibe Play 不會讀取你的按鍵或控制其他應用，因此不會請求此權限。"],
    ["Nothing. Vibe Play finds your terminal from the active application.", "无影响。Vibe Play 会通过当前活动的应用找到你的终端。", "無影響。Vibe Play 會透過目前活動的應用找到你的終端機。"],
    ["Screen Recording", "屏幕录制", "螢幕錄製"],
    ["Vibe Play never captures your screen, so it does not ask for this.", "Vibe Play 从不捕获你的屏幕，因此不会请求此权限。", "Vibe Play 從不捕獲你的螢幕，因此不會請求此權限。"],
    ["Nothing.", "无影响。", "無影響。"],
    ["Network", "网络", "網路"],
    ["Coding agents report to Vibe Play over 127.0.0.1, inside your Mac. The entertainment sites use your normal internet connection.", "编程代理通过 127.0.0.1 在你的 Mac 内部向 Vibe Play 报告。娱乐网站使用你正常的互联网连接。", "程式設計代理透過 127.0.0.1 在你的 Mac 內部向 Vibe Play 報告。娛樂網站使用你正常的網際網路連線。"],
    ["Nothing leaves your Mac except the sites you open.", "除了你打开的网站之外，没有任何内容会离开你的 Mac。", "除了你開啟的網站之外，沒有任何內容會離開你的 Mac。"],
    ["Website", "网站", "網站"],
    ["Support", "支持", "支援"],
    ["Check for updates", "检查更新", "檢查更新"],
    ["Checking for updates…", "正在检查更新…", "正在檢查更新…"],
    ["Vibe Play is up to date.", "Vibe Play 已是最新版本。", "Vibe Play 已是最新版本。"],
    ["An update is available.", "有可用更新。", "有可用更新。"],
    ["Couldn’t check for updates.", "无法检查更新。", "無法檢查更新。"],
    ["Version {0}", "版本 {0}", "版本 {0}"],
    ["Your AI codes. You stay entertained.", "你的 AI 在写代码，你尽情放松。", "你的 AI 在寫程式碼，你盡情放鬆。"],
    ["Quit", "退出", "退出"],
    ["Quit Vibe Play?", "退出 Vibe Play？", "退出 Vibe Play？"],
    ["Automation will stop until you open Vibe Play again.", "在你重新打开 Vibe Play 之前，自动化将停止。", "在你重新開啟 Vibe Play 之前，自動化將停止。"],
    ["Accounts are not available in this build", "此版本不支持账户", "此版本不支援帳號"],
    ["Everything else in Vibe Play works without one.", "Vibe Play 的其他功能无需账户即可使用。", "Vibe Play 的其他功能無需帳號即可使用。"],
    ["You are not signed in", "你尚未登录", "你尚未登入"],
    ["An account is optional. It shows your plan and the devices you use; everything else works without it.", "账户是可选的。它会显示你的套餐和所用设备；其他功能无需账户即可使用。", "帳號是可選的。它會顯示你的方案和所用裝置；其他功能無需帳號即可使用。"],
    ["Sign in or create account", "登录或创建账户", "登入或建立帳號"],
    ["Name", "姓名", "姓名"],
    ["Not set", "未设置", "未設定"],
    ["Email", "邮箱", "電子郵件"],
    ["Verified", "已验证", "已驗證"],
    ["Signed in with", "登录方式", "登入方式"],
    ["Email and password", "邮箱和密码", "電子郵件和密碼"],
    ["Profile picture", "头像", "頭像"],
    ["Plan", "套餐", "方案"],
    ["Free", "免费", "免費"],
    ["Sign out", "退出登录", "登出"],
    ["Delete account…", "删除账户…", "刪除帳號…"],
    ["You are offline. Your account will sync again when you are back online.", "你已离线。恢复联网后，账户将重新同步。", "你已離線。恢復聯網後，帳號將重新同步。"],
    ["Your devices", "你的设备", "你的裝置"],
    ["Device", "设备", "裝置"],
    ["This device", "此设备", "此裝置"],
    ["Last seen {0}", "上次在线：{0}", "上次線上：{0}"],
    ["Sign out of other devices", "退出其他设备上的登录", "登出其他裝置"],
    ["On this version of macOS, sites stay signed in for everyone who uses Vibe Play on this Mac", "在此版本的 macOS 上，使用这台 Mac 上 Vibe Play 的所有人共用网站登录状态", "在此版本的 macOS 上，使用這台 Mac 上 Vibe Play 的所有人共用網站登入狀態"],
    ["{0}. macOS 14 or later keeps them separate for each account.", "{0}。macOS 14 或更高版本会为每个账户分别保存。", "{0}。macOS 14 或更高版本會為每個帳號分別儲存。"],
    ["Your current plan: {0}", "你当前的套餐：{0}", "你目前的方案：{0}"],
    ["Sign in to see your plan.", "登录后查看你的套餐。", "登入後檢視你的方案。"],
    ["Sign in", "登录", "登入"],
    ["For individuals", "适合个人", "適合個人"],
    ["No cost", "免费使用", "免費使用"],
    ["Current plan", "当前套餐", "目前方案"],
    ["Included", "已包含", "已包含"],
    ["Opens Instagram, YouTube or X while your agent works", "代理工作时自动打开 Instagram、YouTube 或 X", "代理工作時自動開啟 Instagram、YouTube 或 X"],
    ["Works with Claude Code, Codex, OMP, OpenCode, Cline, Cursor and Antigravity", "支持 Claude Code、Codex、OMP、OpenCode、Cline、Cursor 和 Antigravity", "支援 Claude Code、Codex、OMP、OpenCode、Cline、Cursor 和 Antigravity"],
    ["Notch widget, sounds and alerts", "刘海悬浮窗、声音和提醒", "瀏海浮動視窗、聲音和提醒"],
    ["Local usage insights", "本地用量洞察", "本地用量洞察"],
    ["Up to {0} signed-in devices", "最多 {0} 台已登录设备", "最多 {0} 台已登入裝置"],
    ["For power users", "适合高级用户", "適合高階使用者"],
    ["Planned", "计划中", "計劃中"],
    ["Pricing will be announced", "价格将另行公布", "價格將另行公佈"],
    ["Upgrade", "升级", "升級"],
    ["Everything in Free", "包含免费版的全部功能", "包含免費版的全部功能"],
    ["More signed-in devices", "更多已登录设备", "更多已登入裝置"],
    ["Priority support", "优先支持", "優先支援"],
    ["Early access to new features", "抢先体验新功能", "搶先體驗新功能"],
    ["Preferences synced across your devices", "偏好设置在你的设备间同步", "偏好設定在你的裝置間同步"],
    ["For teams", "适合团队", "適合團隊"],
    ["Teams", "团队版", "團隊版"],
    ["Talk to us", "联系我们洽谈", "聯絡我們洽談"],
    ["Contact us", "联系我们", "聯絡我們"],
    ["Everything in Pro", "包含 Pro 的全部功能", "包含 Pro 的全部功能"],
    ["Shared billing", "共享账单", "共享帳單"],
    ["Usage overview for the team", "团队用量概览", "團隊用量概覽"],
    ["Paid plans are not available yet: every account is on the Free plan. Nothing here charges you.", "付费套餐暂未推出：所有账户均为免费版。这里不会向你收费。", "付費方案暫未推出：所有帳號均為免費版。這裡不會向你收費。"],
    ["Set up Vibe Play", "设置 Vibe Play", "設定 Vibe Play"],
    ["Sign in to Vibe Play", "登录 Vibe Play", "登入 Vibe Play"],
    ["Your account keeps everything together, so it is all still there when you sign back in.", "你的账户会把一切保存在一起，重新登录后所有内容依然都在。", "你的帳號會把一切儲存在一起，重新登入後所有內容依然都在。"],
    ["Your preferences follow you to any {0}", "你的偏好设置会跟随你到任何{0}上", "你的偏好設定會跟隨你到任何{0}上"],
    ["Your plan and subscription belong to your account", "你的套餐和订阅归属于你的账户", "你的方案和訂閱歸屬於你的帳號"],
    ["Your Instagram, YouTube and X logins are kept for your account on this {0}", "你在这台{0}上的 Instagram、YouTube 和 X 登录信息会保存在你的账户下", "你在這台{0}上的 Instagram、YouTube 和 X 登入資訊會儲存在你的帳號下"],
    ["Connected ✓", "已连接 ✓", "已連線 ✓"],
    ["Not connected", "未连接", "未連線"],
    ["Not found", "未找到", "未找到"],
    ["Connect", "连接", "連線"],
    ["Welcome to Vibe Play", "欢迎使用 Vibe Play", "歡迎使用 Vibe Play"],
    ["Sign in or create your account", "登录或创建你的账户", "登入或建立你的帳號"],
    ["Choose your preferences", "选择你的偏好设置", "選擇你的偏好設定"],
    ["Sign in to Instagram, YouTube and X", "登录 Instagram、YouTube 和 X", "登入 Instagram、YouTube 和 X"],
    ["Pick and connect your coding agent", "选择并连接你的编程代理", "選擇並連線你的程式設計代理"],
    ["Accounts are not available in this build. You can carry on without one.", "此版本不支持账户。你可以不使用账户继续。", "此版本不支援帳號。你可以不使用帳號繼續。"],
    ["You are signed in", "你已登录", "你已登入"],
    ["Your account keeps your preferences and plan. {0}. You need an account to use Vibe Play.", "你的账户会保存你的偏好设置和套餐。{0}。使用 Vibe Play 需要一个账户。", "你的帳號會儲存你的偏好設定和方案。{0}。使用 Vibe Play 需要一個帳號。"],
    ["Your account keeps your preferences and plan, and your Instagram, YouTube and X logins stay with it on this {0}. You need an account to use Vibe Play.", "你的账户会保存你的偏好设置和套餐，你在这台{0}上的 Instagram、YouTube 和 X 登录信息也会保存在其中。使用 Vibe Play 需要一个账户。", "你的帳號會儲存你的偏好設定和方案，你在這台{0}上的 Instagram、YouTube 和 X 登入資訊也會儲存在其中。使用 Vibe Play 需要一個帳號。"],
    ["A sign-in window opens. This page moves on by itself when you are signed in.", "会打开一个登录窗口。登录后，此页面会自动继续。", "會開啟一個登入視窗。登入後，此頁面會自動繼續。"],
    ["Your preferences", "你的偏好设置", "你的偏好設定"],
    ["You can change all of this later in Settings.", "你之后可以在“设置”中更改这些内容。", "你之後可以在“設定”中更改這些內容。"],
    ["Entertainment sites", "娱乐网站", "娛樂網站"],
    ["Which sites Vibe Play may open while your agent works", "代理工作时，Vibe Play 可以打开哪些网站", "代理工作時，Vibe Play 可以開啟哪些網站"],
    ["Open first", "优先打开", "優先開啟"],
    ["Hide the window", "隐藏窗口", "隱藏視窗"],
    ["Close it", "关闭窗口", "關閉視窗"],
    ["Sign in in the window that opened. This page updates by itself.", "请在打开的窗口中登录。此页面会自动更新。", "請在開啟的視窗中登入。此頁面會自動更新。"],
    ["Sign in in the window that opened, then tick “I’m signed in”.", "请在打开的窗口中登录，然后勾选“我已登录”。", "請在開啟的視窗中登入，然後勾選“我已登入”。"],
    ["Not signed in yet", "尚未登录", "尚未登入"],
    ["Signed in ✓", "已登录 ✓", "已登入 ✓"],
    ["Sign in to your entertainment sites", "登录你的娱乐网站", "登入你的娛樂網站"],
    ["Vibe Play opens these in its own browser window. Your logins stay on this {0}.", "Vibe Play 会在自己的浏览器窗口中打开这些网站。你的登录信息只保存在这台{0}上。", "Vibe Play 會在自己的瀏覽器視窗中開啟這些網站。你的登入資訊只儲存在這台{0}上。"],
    ["No site is switched on. Go back and turn on at least one.", "没有开启任何网站。请返回并至少开启一个。", "沒有開啟任何網站。請返回並至少開啟一個。"],
    ["You can skip this and sign in later from the notch.", "你可以跳过此步，稍后从刘海中登录。", "你可以跳過此步，稍後從劉海中登入。"],
    ["Which coding agent do you use most?", "你最常用哪个编程代理？", "你最常用哪個程式設計代理？"],
    ["Vibe Play connects this one first. You can add others on the next page.", "Vibe Play 会先连接这个代理。你可以在下一页添加其他代理。", "Vibe Play 會先連線這個代理。你可以在下一頁新增其他代理。"],
    ["Primary coding agent", "主要编程代理", "主要程式設計代理"],
    ["Detected on this {0}", "在这台{0}上已检测到", "在這台{0}上已偵測到"],
    ["Not found on this {0}", "在这台{0}上未找到", "在這台{0}上未找到"],
    ["Other agents I use", "我使用的其他代理", "我使用的其他代理"],
    ["Connect {0}", "连接 {0}", "連線 {0}"],
    ["Connect your coding agents", "连接你的编程代理", "連線你的程式設計代理"],
    ["Vibe Play needs to know when your agent starts and stops working.", "Vibe Play 需要知道你的代理何时开始和停止工作。", "Vibe Play 需要知道你的代理何時開始和停止工作。"],
    ["You are all set", "一切就绪", "一切就緒"],
    ["Give your coding agent a prompt: Vibe Play opens by itself.", "给你的编程代理一个提示词：Vibe Play 会自动打开。", "給你的程式設計代理一個提示詞：Vibe Play 會自動開啟。"],
    ["Not signed in (optional)", "未登录（可选）", "未登入（可選）"],
    ["{0} signed in", "已登录 {0} 个", "已登入 {0} 個"],
    ["Sign in later from the notch", "稍后从刘海中登录", "稍後從劉海中登入"],
    ["Main coding agent", "主要编程代理", "主要程式設計代理"],
    ["connected", "已连接", "已連線"],
    ["Not chosen", "未选择", "未選擇"],
    ["Coding agents connected", "已连接的编程代理", "已連線的程式設計代理"],
    ["The notch sits at the top of your screen. Press {0} to turn automation on or off.", "刘海位于屏幕顶部。按 {0} 可开启或关闭自动化。", "劉海位於螢幕頂部。按 {0} 可開啟或關閉自動化。"],
    ["Back", "返回", "返回"],
    ["Skip setup", "跳过设置", "跳過設定"],
    ["Get started", "开始使用", "開始使用"],
    ["Start using Vibe Play", "开始使用 Vibe Play", "開始使用 Vibe Play"],
    ["Skip for now", "暂时跳过", "暫時跳過"],
    ["Next", "下一步", "下一步"],
    ["Expand Vibe Play", "展开 Vibe Play", "展開 Vibe Play"],
    ["Collapse Vibe Play", "收起 Vibe Play", "收起 Vibe Play"],
    ["Expand", "展开", "展開"],
    ["Dismiss notification", "关闭通知", "關閉通知"],
    ["Needs you", "需要你", "需要你"],
    ["The agent", "代理", "代理"],
    ["{0} finished! ✨", "{0} 已完成！✨", "{0} 已完成！✨"],
    ["You can get back to your code.", "你可以回去继续写代码了。", "你可以回去繼續寫程式碼了。"],
    ["Starting", "启动中", "啟動中"],
    ["Started {0}", "开始于 {0}", "開始於 {0}"],
    ["Using {0}", "正在使用 {0}", "正在使用 {0}"],
    ["Open, waiting for your prompt", "已打开，等待你的提示词", "已開啟，等待你的提示詞"],
    ["Last activity {0}", "最近活动：{0}", "最近活動：{0}"],
    ["No more detail from this agent.", "此代理没有更多详情。", "此代理沒有更多詳情。"],
    ["Jump to this session", "跳转到此会话", "前往到此工作階段"],
    ["+{0} more", "另有 {0} 个", "另有 {0} 個"],
    ["{0} has a question", "{0} 有一个问题", "{0} 有一個問題"],
    ["{0} proposes a plan", "{0} 提出了一个计划", "{0} 提出了一個計劃"],
    ["{0} asks to use {1}", "{0} 请求使用 {1}", "{0} 請求使用 {1}"],
    ["a tool", "一个工具", "一個工具"],
    ["Approve plan", "批准计划", "批准計劃"],
    ["Allow", "允许", "允許"],
    ["Keep planning", "继续规划", "繼續規劃"],
    ["Deny", "拒绝", "拒絕"],
    ["Ask in terminal", "在终端中询问", "在終端機中詢問"],
    ["Open {0}", "打开 {0}", "開啟 {0}"],
    ["Open entertainment", "打开娱乐", "開啟娛樂"],
    ["Hide the entertainment window", "隐藏娱乐窗口", "隱藏娛樂視窗"],
    ["Unmute", "取消静音", "取消靜音"],
    ["Mute", "静音", "靜音"],
    ["Unmute sounds", "取消静音", "取消靜音"],
    ["Mute sounds", "静音", "靜音"],
    ["Automation paused", "自动化已暂停", "自動化已暫停"],
    ["Agents are still being watched.", "仍在监视代理。", "仍在監視代理。"],
    ["{0} closing", "{0} 即将关闭", "{0} 即將關閉"],
    ["Closing automatically.", "将自动关闭。", "將自動關閉。"],
    ["{0} open", "{0} 已打开", "{0} 已開啟"],
    ["{0} active", "{0} 使用中", "{0} 使用中"],
    ["Closes when the session finishes.", "会话结束时关闭。", "工作階段結束時關閉。"],
    ["Stays open until every session finishes.", "会一直保持打开，直到所有会话结束。", "會一直保持開啟，直到所有工作階段結束。"],
    ["Opening {0}…", "正在打开 {0}…", "正在開啟 {0}…"],
    ["Entertainment hidden", "娱乐已隐藏", "娛樂已隱藏"],
    ["Open it from here any time.", "你随时可以从这里打开。", "你隨時可以從這裡開啟。"],
    ["{0} started working.", "{0} 开始工作了。", "{0} 開始工作了。"],
    ["{0} is opening.", "{0} 正在打开。", "{0} 正在開啟。"],
    ["{0} AI coding sessions are now active.", "现在有 {0} 个 AI 编程会话正在进行。", "現在有 {0} 個 AI 程式設計工作階段正在進行。"],
    ["{0} needs you.", "{0} 需要你。", "{0} 需要你。"],
    ["Check its terminal.", "请查看它的终端。", "請檢視它的終端機。"],
    ["{0} sessions need you.", "有 {0} 个会话需要你。", "有 {0} 個工作階段需要你。"],
    ["{0} encountered an error.", "{0} 遇到了错误。", "{0} 遇到了錯誤。"],
    ["Check your coding session.", "请检查你的编程会话。", "請檢查你的程式設計工作階段。"],
    ["{0} sessions encountered errors.", "有 {0} 个会话出错。", "有 {0} 個工作階段出錯。"],
    ["Your entertainment window is closing.", "你的娱乐窗口即将关闭。", "你的娛樂視窗即將關閉。"],
    ["{0} finished its task.", "{0} 已完成任务。", "{0} 已完成任務。"],
    ["All coding sessions completed.", "所有编程会话均已完成。", "所有程式設計工作階段均已完成。"],
    ["{0} completed.", "{0} 已完成。", "{0} 已完成。"],
    ["{0} sessions completed.", "{0} 个会话已完成。", "{0} 個工作階段已完成。"],
    ["{0} is still working. {1} stays open.", "{0} 仍在工作。{1} 保持打开。", "{0} 仍在工作。{1} 保持開啟。"],
    ["{0} sessions are still working. {1} stays open.", "仍有 {0} 个会话在工作。{1} 保持打开。", "仍有 {0} 個工作階段在工作。{1} 保持開啟。"],
    ["{0} is still working.", "{0} 仍在工作。", "{0} 仍在工作。"],
    ["{0} sessions are still working.", "仍有 {0} 个会话在工作。", "仍有 {0} 個工作階段在工作。"],
    ["{0} is ready.", "{0} 已就绪。", "{0} 已就緒。"],
    ["Behavior", "行为", "行為"],
    ["Keep the island open until I decide", "在我决定前保持展开", "在我決定前保持展開"],
    ["A permission request or question stays open until you answer it; clicking elsewhere or pressing Esc does not close it.", "权限请求或问题会一直展开，直到你回答；点击别处或按 Esc 都不会关闭它。", "權限請求或問題會一直展開，直到你回答；點擊他處或按 Esc 都不會關閉它。"],
    ["Skip notifications for the terminal in front", "跳过最前面终端的通知", "略過最前方終端機的通知"],
    ["A finished task is not announced while its own terminal is the window you are using.", "当你正在使用任务所在的终端时，不会提示该任务已完成。", "當你正在使用任務所在的終端機時，不會提示該任務已完成。"],
    ["Haptic feedback", "触感反馈", "觸覺回饋"],
    ["A light trackpad tap when the island opens.", "展开时触控板轻轻震动一下。", "展開時觸控板輕輕震動一下。"],
    ["Broken", "已损坏", "已損壞"],
    ["Needs repair", "需要修复", "需要修復"],
    ["Local bridge not running", "本地桥接未运行", "本機橋接未執行"],
    ["Check now", "立即检查", "立即檢查"],
    ["Repair all", "全部修复", "全部修復"],
    ["Not checked yet.", "尚未检查。", "尚未檢查。"],
    ["Every connected agent is healthy.", "所有已连接的代理都正常。", "所有已連線的代理都正常。"],
    ["{0} connection needs attention.", "{0} 个连接需要处理。", "{0} 個連線需要處理。"],
    ["{0} connections need attention.", "{0} 个连接需要处理。", "{0} 個連線需要處理。"],
    ["Connection health", "连接状态", "連線狀態"],
    ["Hook health", "钩子状态", "Hook 狀態"],
    ["Repair hooks automatically", "自动修复钩子", "自動修復 Hook"],
    ["If Vibe Play was moved, or an agent update removed its hooks, Vibe Play puts them back. Only for agents you connected; a hook you removed stays removed.", "如果 Vibe Play 被移动，或代理更新删除了钩子，Vibe Play 会把它们装回去。只针对你已连接的代理；你移除的钩子不会被装回。", "如果 Vibe Play 被移動，或代理更新刪除了 Hook，Vibe Play 會把它們裝回去。只針對你已連線的代理；你移除的 Hook 不會被裝回。"],
    ["An agent needs you", "代理需要你时", "代理需要你時"],
    ["A permission request, a question or a prompt that waits for your answer.", "权限请求、问题或等待你回答的提示。", "權限請求、問題或等待你回答的提示。"],
    ["One agent finishing, and every agent having finished.", "单个代理完成，以及所有代理都完成。", "單個代理完成，以及所有代理都完成。"],
    ["Entertainment is ready", "娱乐已就绪", "娛樂已就緒"],
    ["When you open it by hand and no agent is working.", "你手动打开且没有代理在工作时。", "你手動開啟且沒有代理在工作時。"],
    ["Show a notification when", "在以下情况显示通知", "在以下情況顯示通知"],
    ["Show Codex limits", "显示 Codex 额度", "顯示 Codex 額度"],
    ["Read from Codex's own session logs on this PC.", "读取这台电脑上 Codex 自己的会话日志。", "讀取這台電腦上 Codex 自己的工作階段日誌。"],
    ["Read from Codex's own session logs on this Mac.", "读取这台 Mac 上 Codex 自己的会话日志。", "讀取這台 Mac 上 Codex 自己的工作階段日誌。"],
    ["View release", "查看发布页", "檢視發佈頁"],
    ["Check for updates automatically", "自动检查更新", "自動檢查更新"],
    ["Reply to {0}…", "回复 {0}…", "回覆 {0}…"],
    ["Send", "发送", "傳送"],
    ["Deny and stop Claude", "拒绝并停止 Claude", "拒絕並停止 Claude"],
    ["Deny this and interrupt the turn", "拒绝并中断本轮", "拒絕並中斷本輪"],
    ["Not installed on this PC.", "未安装在这台电脑上。", "未安裝在這台電腦上。"],
    ["Input Monitoring", "输入监控", "輸入監控"],
    ["Needs approval", "需要批准", "需要批准"],
    ["Needs answer", "需要回答", "需要回答"],
    ["In progress", "进行中", "進行中"],
    ["Just done", "刚完成", "剛完成"],
    ["{0} session", "{0} 个会话", "{0} 個工作階段"],
    ["{0} sessions", "{0} 个会话", "{0} 個工作階段"],
    ["{0} waiting", "{0} 个等待中", "{0} 個等待中"],
    ["{0} running", "{0} 个运行中", "{0} 個執行中"],
    ["{0} done", "{0} 个已完成", "{0} 個已完成"],
    ["{0} idle", "{0} 个空闲", "{0} 個閒置"],
    ["Show all {0}", "显示全部 {0} 个", "顯示全部 {0} 個"],
    ["Submit", "提交", "提交"],
    ["Send answer", "发送回答", "傳送回答"],
    ["Send reply", "发送回复", "傳送回覆"],
    ["Other", "其他", "其他"],
    ["Type your answer…", "输入你的回答…", "輸入你的回答…"],
    ["Or type a reply…", "或输入回复…", "或輸入回覆…"],
    ["The task ended with an error", "任务因错误而结束", "任務因錯誤而結束"],
    ["Error: {0}", "错误：{0}", "錯誤：{0}"],
    ["remote", "远程", "遠端"],
    ["Island", "岛", "島"],
    ["Session list", "会话列表", "工作階段列表"],
    ["Island cards", "岛上卡片", "島上卡片"],
    ["Open by itself", "自动展开", "自動展開"],
    ["Show file", "显示文件", "顯示檔案"],
    ["Show in Finder", "在 Finder 中显示", "在 Finder 中顯示"],
    ["Show in Explorer", "在资源管理器中显示", "在資源管理器中顯示"],
    ["All agents", "所有代理", "所有代理"],
    ["Connect everything", "全部连接", "全部連接"],
    ["{0} detected agent is not connected yet.", "有 {0} 个已检测到的代理尚未连接。", "有 {0} 個已偵測到的代理尚未連接。"],
    ["{0} detected agents are not connected yet.", "有 {0} 个已检测到的代理尚未连接。", "有 {0} 個已偵測到的代理尚未連接。"],
    ["Every detected agent is connected.", "所有已检测到的代理都已连接。", "所有已偵測到的代理都已連接。"],
    ["Agents that are set up by hand are never touched.", "手动设置的代理不会被改动。", "手動設定的代理不會被更動。"],
    ["Install all", "全部安装", "全部安裝"],
    ["Remove all", "全部移除", "全部移除"],
    ["Claude Code configuration folder", "Claude Code 配置文件夹", "Claude Code 設定資料夾"],
    ["Folder", "文件夹", "資料夾"],
    ["Choose…", "选择…", "選擇…"],
    ["Use default", "使用默认", "使用預設"],
    ["Only needed when Claude Code keeps its configuration somewhere else (CLAUDE_CONFIG_DIR). Hooks, usage numbers and transcripts are read from this folder. Hooks in the old folder are not removed.", "仅当 Claude Code 把配置放在别处（CLAUDE_CONFIG_DIR）时才需要。钩子、用量数据和对话记录都从该文件夹读取。旧文件夹中的钩子不会被移除。", "僅當 Claude Code 把設定放在別處（CLAUDE_CONFIG_DIR）時才需要。鉤子、用量資料和對話記錄都從該資料夾讀取。舊資料夾中的鉤子不會被移除。"],
    ["Claude config folder set to {0}.", "Claude 配置文件夹已设为 {0}。", "Claude 設定資料夾已設為 {0}。"],
    ["Not kept open", "未保持连接", "未保持連線"],
    ["Connecting…", "正在连接…", "正在連線…"],
    ["Connected", "已连接", "已連線"],
    ["Set up", "设置", "設定"],
    ["Test", "测试", "測試"],
    ["Remove hooks", "移除钩子", "移除鉤子"],
    ["Forget", "忘记", "忘記"],
    ["Keep connected", "保持连接", "保持連線"],
    ["Manual connection", "手动连接", "手動連線"],
    ["Instead of Keep connected, open the forward yourself:", "不使用“保持连接”时，可自己建立转发：", "不使用「保持連線」時，可自己建立轉發："],
    ["Or add this to ~/.ssh/config (the forward then opens whenever you ssh to it):", "或把它加入 ~/.ssh/config（之后每次 ssh 到该机器都会自动转发）：", "或把它加入 ~/.ssh/config（之後每次 ssh 到該機器都會自動轉發）："],
    ["Copy", "复制", "複製"],
    ["Copied", "已复制", "已複製"],
    ["Working…", "处理中…", "處理中…"],
    ["Press Set up to put the hook client on this machine, then Test.", "点按“设置”把钩子客户端装到这台机器上，然后点“测试”。", "點按「設定」把鉤子用戶端裝到這台機器上，然後點「測試」。"],
    ["Add", "添加", "新增"],
    ["ssh was not found on this computer. Install the OpenSSH client to use remote machines.", "在这台电脑上找不到 ssh。请安装 OpenSSH 客户端以使用远程机器。", "在這台電腦上找不到 ssh。請安裝 OpenSSH 用戶端以使用遠端機器。"],
    ["{0} remote session is active.", "有 {0} 个远程会话正在运行。", "有 {0} 個遠端工作階段正在執行。"],
    ["{0} remote sessions are active.", "有 {0} 个远程会话正在运行。", "有 {0} 個遠端工作階段正在執行。"],
    ["No remote sessions right now.", "目前没有远程会话。", "目前沒有遠端工作階段。"],
    ["Machines are let in with an access token that stays on this computer and on the machines you set up. It never opens anything but the hook relay.", "机器凭访问令牌接入，该令牌只保存在这台电脑和你设置过的机器上，只能用于钩子转发，不能访问其他内容。", "機器憑存取權杖接入，該權杖只儲存在這台電腦和你設定過的機器上，只能用於鉤子轉發，不能存取其他內容。"],
    ["An access token is created the first time you set up a machine.", "第一次设置机器时会创建访问令牌。", "第一次設定機器時會建立存取權杖。"],
    ["Renew access token", "更新访问令牌", "更新存取權杖"],
    ["Remote machines (SSH)", "远程机器（SSH）", "遠端機器（SSH）"],
    ["Claude Code on other machines", "其他机器上的 Claude Code", "其他機器上的 Claude Code"],
    ["Add a machine you reach with ssh. Vibe Play puts a small hook client on it and forwards a port back to this computer, so its sessions and permission requests show up here. It uses your ssh keys; it never asks for a password.", "添加一台你可以用 ssh 连接的机器。Vibe Play 会在其上放一个小型钩子客户端，并把一个端口转发回这台电脑，让它的会话和权限请求显示在这里。它使用你的 ssh 密钥，不会询问密码。", "新增一台你可以用 ssh 連線的機器。Vibe Play 會在其上放一個小型鉤子用戶端，並把一個連接埠轉發回這台電腦，讓它的工作階段和權限請求顯示在這裡。它使用你的 ssh 金鑰，不會詢問密碼。"],
    ["Phone notifications", "手机通知", "手機通知"],
    ["Notify my phone", "通知我的手机", "通知我的手機"],
    ["Sends approval requests, questions and finished tasks to a phone on the same network, which can answer them. Off until you turn it on.", "把审批请求、问题和已完成的任务发送到同一网络中的手机，手机也可以直接回答。开启前保持关闭。", "把審批請求、問題和已完成的任務傳送到同一網路中的手機，手機也可以直接回答。開啟前保持關閉。"],
    ["Listening on port {0}.", "正在监听端口 {0}。", "正在監聽連接埠 {0}。"],
    ["The local bridge is not running.", "本地桥接服务未运行。", "本機橋接服務未執行。"],
    ["Starting…", "正在启动…", "正在啟動…"],
    ["Open on your phone", "在手机上打开", "在手機上開啟"],
    ["Pairing code", "配对码", "配對碼"],
    ["Type it on your phone to pair. It is valid for two minutes.", "在手机上输入它即可配对，两分钟内有效。", "在手機上輸入它即可配對，兩分鐘內有效。"],
    ["Changes in {0} s", "{0} 秒后更换", "{0} 秒後更換"],
    ["New code", "新配对码", "新配對碼"],
    ["Paired phones", "已配对的手机", "已配對的手機"],
    ["{0} connected now, {1} paired", "当前已连接 {0} 部，已配对 {1} 部", "目前已連線 {0} 部，已配對 {1} 部"],
    ["Forget all phones", "忘记所有手机", "忘記所有手機"],
    ["Your phone must be on the same network. Open the address above in its browser, type the code, and it can approve, deny or answer from there and is told when a task finishes. Nothing leaves your network.", "手机必须与这台电脑在同一网络。在手机浏览器中打开上面的地址并输入配对码，就可以在手机上批准、拒绝或回答，并在任务完成时收到通知。数据不会离开你的网络。", "手機必須與這台電腦在同一網路。在手機瀏覽器中開啟上面的位址並輸入配對碼，就可以在手機上批准、拒絕或回答，並在任務完成時收到通知。資料不會離開你的網路。"],
    ["Current display", "当前显示器", "目前顯示器"],
    ["Layout", "布局", "版面"],
    ["Not placed yet", "尚未放置", "尚未放置"],
    ["Notch style, top centre", "刘海样式，顶部居中", "瀏海樣式，頂部置中"],
    ["Floating pill, in a corner", "悬浮胶囊，位于角落", "浮動膠囊，位於角落"],
    ["Export diagnostics", "导出诊断信息", "匯出診斷資訊"],
    ["Diagnostics", "诊断", "診斷"],
    ["Saving…", "正在保存…", "正在儲存…"],
    ["Saves what a support request needs. Nothing is sent anywhere.", "保存提交支持请求所需的信息，不会向任何地方发送。", "儲存提交支援請求所需的資訊，不會向任何地方傳送。"],
    ["SSH", "SSH", "SSH"],
    ["The machine's host key is not trusted yet. Connect once from a terminal (ssh user@host), accept the key, then try again.", "尚未信任该机器的主机密钥。请先在终端里连接一次（ssh user@host）并接受密钥，然后再试。", "尚未信任該機器的主機金鑰。請先在終端機裡連線一次（ssh user@host）並接受金鑰，然後再試。"],
    ["ssh was refused. Vibe Play cannot type a password: add your key to the machine (ssh-copy-id) or load it into the ssh-agent, then try again.", "ssh 被拒绝。Vibe Play 无法输入密码：请把你的密钥添加到该机器（ssh-copy-id）或载入 ssh-agent，然后再试。", "ssh 被拒絕。Vibe Play 無法輸入密碼：請把你的金鑰新增到該機器（ssh-copy-id）或載入 ssh-agent，然後再試。"],
    ["The host name was not found. Check the spelling, or the Host name in your ~/.ssh/config.", "找不到该主机名。请检查拼写，或 ~/.ssh/config 中的 Host 名称。", "找不到該主機名稱。請檢查拼寫，或 ~/.ssh/config 中的 Host 名稱。"],
    ["The machine could not be reached over ssh. Check that it is on, reachable from here, and that its ssh server is running.", "无法通过 ssh 连接到该机器。请检查它是否开机、能否从这里访问，以及它的 ssh 服务是否在运行。", "無法透過 ssh 連線到該機器。請檢查它是否開機、能否從這裡存取，以及它的 ssh 服務是否在執行。"],
    ["Port {0} on the machine is taken, probably by an older connection. Close it (or wait a minute for it to time out) and try again.", "机器上的端口 {0} 已被占用，可能是旧的连接。请关闭它（或等一分钟让它超时）后再试。", "機器上的連接埠 {0} 已被占用，可能是舊的連線。請關閉它（或等一分鐘讓它逾時）後再試。"],
    ["The hook client is not installed on the machine. Press Set up.", "该机器上未安装钩子客户端。请点“设置”。", "該機器上未安裝鉤子用戶端。請點「設定」。"],
    ["Python 3 was not found on the machine. The hook client needs python3 (3.6 or newer).", "在该机器上找不到 Python 3。钩子客户端需要 python3（3.6 或更高版本）。", "在該機器上找不到 Python 3。鉤子用戶端需要 python3（3.6 或更高版本）。"],
    ["The hook client and Claude Code's hooks are installed on the machine.", "钩子客户端和 Claude Code 的钩子已安装到该机器上。", "鉤子用戶端和 Claude Code 的鉤子已安裝到該機器上。"],
    ["The hook client is up to date; Claude Code's hooks were already in place.", "钩子客户端已是最新；Claude Code 的钩子本来就已就位。", "鉤子用戶端已是最新；Claude Code 的鉤子本來就已就位。"],
    ["Vibe Play's hooks and client are removed from the machine.", "Vibe Play 的钩子和客户端已从该机器移除。", "Vibe Play 的鉤子和用戶端已從該機器移除。"],
    ["The machine reaches Vibe Play.", "该机器可以连接到 Vibe Play。", "該機器可以連線到 Vibe Play。"],
    ["The machine reaches Vibe Play {0}.", "该机器可以连接到 Vibe Play {0}。", "該機器可以連線到 Vibe Play {0}。"],
    ["The access token changed. Press Set up again so this machine gets the new one.", "访问令牌已更改。请再次点“设置”，让这台机器拿到新令牌。", "存取權杖已變更。請再次點「設定」，讓這台機器拿到新權杖。"],
    ["The machine did not answer in time.", "该机器未在规定时间内响应。", "該機器未在規定時間內回應。"],
    ["The connection ended.", "连接已结束。", "連線已結束。"],
    ["The bridge refused the app's token.", "桥接服务拒绝了应用的令牌。", "橋接服務拒絕了應用程式的權杖。"],
    ["Claude config folder changed to {0}. Hooks in {1} were not removed; remove them there if you no longer need them.", "Claude 配置文件夹已更改为 {0}。{1} 中的钩子未被移除；如果不再需要，请到那里手动移除。", "Claude 設定資料夾已變更為 {0}。{1} 中的鉤子未被移除；如果不再需要，請到那裡手動移除。"],
    ["Disconnect", "断开连接", "中斷連線"],
  ];
  /* templates whose parts are numbers: they never match a longer text that merely ends the same way */
  const NUMERIC = new Set([
    "{0} time",
    "{0} session",
    "{0} sessions",
    "{0} waiting",
    "{0} running",
    "{0} done",
    "{0} idle",
    "Show all {0}",
    "{0} times",
    "{0} s",
    "{0} s ago",
    "{0} min ago",
    "{0} h ago",
    "{0} d ago",
    "{0} active sessions",
    "{0}% used",
    "+{0} more",
    "{0} signed in",
    "{0} AI coding sessions are now active.",
    "{0} sessions need you.",
    "{0} sessions encountered errors.",
    "{0} sessions completed.",
    "{0} sessions are still working.",
    "{0} sessions are still working. {1} stays open.",
    "{0} agents working",
    "{0} connection needs attention.",
    "{0} connections need attention.",
    "Up to {0} signed-in devices",
  ]);
  const CODES = ["en", "zh-Hans", "zh-Hant"];
  const COL = { "zh-Hans": 1, "zh-Hant": 2 };
  const DOT = " \u00b7 ";

  const EXACT = { "zh-Hans": new Map(), "zh-Hant": new Map() };
  const TEMPLATES = [];
  const splitTemplate = tpl => {
    const lits = []; let last = 0, n = 0, m;
    const re = /\{(\d+)\}/g;
    while ((m = re.exec(tpl))) { lits.push(tpl.slice(last, m.index)); last = m.index + m[0].length; n++; }
    lits.push(tpl.slice(last));
    return n ? lits : null;
  };
  for (const row of ROWS) {
    for (const code in COL) EXACT[code].set(row[0], row[COL[code]]);
    const lits = splitTemplate(row[0]);
    if (lits) TEMPLATES.push({ lits, row, weight: lits.reduce((a, l) => a + l.length, 0), numeric: NUMERIC.has(row[0]) });
  }

  /* the parts of `text` that fill a template with these literal parts, or null */
  function matchParts(lits, text, numeric) {
    const first = lits[0], last = lits[lits.length - 1];
    if (!text.startsWith(first) || text.length < first.length + last.length || !text.endsWith(last)) return null;
    let body = text.slice(first.length, text.length - last.length);
    const out = [];
    for (let i = 1; i < lits.length - 1; i++) {
      if (!lits[i]) return null;
      const at = body.indexOf(lits[i]);
      if (at < 0) return null;
      out.push(body.slice(0, at)); body = body.slice(at + lits[i].length);
    }
    out.push(body);
    if (!out.every(p => p && (!numeric || /^[\d.,]+$/.test(p)))) return null;
    return out;
  }
  const fill = (tpl, args) => tpl.replace(/\{(\d+)\}/g, (m, i) => (+i < args.length ? args[+i] : m));

  let cur = "en";
  const memo = { "zh-Hans": new Map(), "zh-Hant": new Map() };

  /* an English text or template in `lang`: an exact row, else each side of a " · " join, else the template it was made from (its parts
     are translated too), else the text as it is */
  function loc(text, lang) {
    lang = lang || cur;
    if (lang === "en" || !text) return text;
    const ex = EXACT[lang].get(text);
    if (ex !== undefined) return ex;
    const cache = memo[lang];
    const hit = cache.get(text);
    if (hit !== undefined) return hit;
    let out = text;
    if (text.indexOf(DOT) >= 0) {
      out = text.split(DOT).map(p => loc(p, lang)).join(DOT);
    } else {
      let best = null;
      for (const t of TEMPLATES) {
        const parts = matchParts(t.lits, text, t.numeric);
        if (parts && (!best || t.weight > best.t.weight)) best = { t, parts };
      }
      if (best) out = fill(best.t.row[COL[lang]], best.parts.map(p => loc(p, lang)));
    }
    if (cache.size > 3000) cache.clear();
    cache.set(text, out);
    return out;
  }

  /* explicit lookup for text the page builds itself: t("Show on display"), t("{0} signed in", 3) */
  const t = (key, ...args) => fill(loc(key), args);

  /* Open Island's AppLanguage.resolvedCode: Traditional-script and Taiwan / Hong Kong / Macao Chinese is zh-Hant, other Chinese zh-Hans */
  function fromSystemTag(tag) {
    const s = String(tag || "").trim().replace(/_/g, "-").toLowerCase();
    if (["zh-hant", "zh-tw", "zh-hk", "zh-mo"].some(p => s.startsWith(p))) return "zh-Hant";
    return s.startsWith("zh") ? "zh-Hans" : "en";
  }
  const resolve = (setting, tag) => (CODES.includes(setting) ? setting : fromSystemTag(tag));

  /* ---------- the DOM layer ---------- */
  const SKIP = "script,style,textarea,pre,code,kbd,[translate=no]";
  const ATTRS = ["aria-label", "title", "placeholder", "alt"];
  const TX = new WeakMap();   // text node -> { orig, shown }
  const AT = new WeakMap();   // element -> { attr: { orig, shown } }
  const LETTER = /[A-Za-z]/;

  function translateKeepSpace(s) {
    const m = /^(\s*)([\s\S]*?)(\s*)$/.exec(s);
    return m[2] ? m[1] + loc(m[2]) + m[3] : s;
  }
  function skipped(el) { return !el || (el.closest && el.closest(SKIP)); }

  function syncText(node) {
    if (node.nodeType !== 3 || skipped(node.parentElement)) return;
    let rec = TX.get(node);
    if (!rec || node.data !== rec.shown) rec = { orig: node.data, shown: null };
    const out = cur === "en" || !LETTER.test(rec.orig) ? rec.orig : translateKeepSpace(rec.orig);
    if (out !== node.data) node.data = out;
    rec.shown = out; TX.set(node, rec);
  }
  function syncAttr(el, name) {
    if (!el.getAttribute || skipped(el)) return;
    const v = el.getAttribute(name);
    if (v == null) return;
    let all = AT.get(el); if (!all) { all = {}; AT.set(el, all); }
    let rec = all[name];
    if (!rec || v !== rec.shown) rec = { orig: v, shown: null };
    const out = cur === "en" || !LETTER.test(rec.orig) ? rec.orig : translateKeepSpace(rec.orig);
    if (out !== v) el.setAttribute(name, out);
    rec.shown = out; all[name] = rec;
  }
  function walk(root) {
    if (!root) return;
    if (root.nodeType === 3) { syncText(root); return; }
    if (root.nodeType !== 1 && root.nodeType !== 9 && root.nodeType !== 11) return;
    const base = root.nodeType === 9 ? root.documentElement : root;
    if (base && base.nodeType === 1) for (const a of ATTRS) syncAttr(base, a);
    const w = document.createTreeWalker(root, 1 | 4);
    for (let n = w.nextNode(); n; n = w.nextNode()) {
      if (n.nodeType === 3) syncText(n);
      else for (const a of ATTRS) if (n.hasAttribute(a)) syncAttr(n, a);
    }
  }

  let observer = null;
  function observe() {
    if (observer || typeof MutationObserver === "undefined") return;
    observer = new MutationObserver(recs => {
      for (const r of recs) {
        if (r.type === "characterData") syncText(r.target);
        else if (r.type === "attributes") syncAttr(r.target, r.attributeName);
        else r.addedNodes.forEach(walk);
      }
    });
    observer.observe(document, { subtree: true, childList: true, characterData: true, attributes: true, attributeFilter: ATTRS });
  }

  function setLang(code) {
    if (!CODES.includes(code) || code === cur) return false;
    cur = code;
    document.documentElement.lang = code;
    walk(document);
    return true;
  }

  /* what is on screen in English although the language is not: for the page test (`tests/i18n_audit.js`) */
  function audit() {
    const out = new Set();
    const w = document.createTreeWalker(document.body || document, 4);
    for (let n = w.nextNode(); n; n = w.nextNode()) {
      const rec = TX.get(n);
      const orig = (rec ? rec.orig : n.data).trim();
      if (!LETTER.test(orig) || skipped(n.parentElement)) continue;
      if (cur !== "en" && loc(orig) === orig) out.add(orig);
    }
    return Array.from(out);
  }
  const rows = () => ROWS.map(r => r.slice());

  const boot = root.__WP_LANG || (() => { try { return new URLSearchParams(root.location.search).get("lang"); } catch (e) { return null; } })() || (root.ipc ? "en" : fromSystemTag(root.navigator && root.navigator.language));
  const api = { t, loc, setLang, lang: () => cur, resolve, fromSystemTag, audit, rows, codes: CODES, observe, walk };
  root.I18N = api;
  if (typeof document !== "undefined") {
    if (CODES.includes(boot)) { cur = boot; document.documentElement.lang = boot; }
    walk(document); observe();
  }
})(typeof window !== "undefined" ? window : globalThis);
