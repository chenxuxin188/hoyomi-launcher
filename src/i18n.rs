//! Interface text in Japanese and Korean.
//!
//! Chinese and English are written where they are used, as a pair:
//! `t("取消", "Cancel")`. Japanese and Korean are looked up here by that
//! pair, so one English word used for two different things ("Install" as a
//! button and as a heading) can still be told apart. A pair missing from the
//! table shows in English; the tests at the bottom fail when one is.
//!
//! A `{}` in a sentence is where a name or number goes (see [`tr1`]): the
//! word order differs between these languages, so such sentences are
//! translated whole instead of being glued together from pieces. Two names
//! or numbers go where it says `{1}` and `{2}` (see [`tr2`]): numbered,
//! because their order is not the same in every language either.

use crate::settings::Lang;
use std::collections::HashMap;
use std::sync::OnceLock;

/// Chinese, English, Japanese, Korean.
type Row = (&'static str, &'static str, &'static str, &'static str);

/// `zh` or `en` as they are, or their Japanese / Korean counterpart.
pub fn tr(lang: Lang, zh: &'static str, en: &'static str) -> &'static str {
    match lang {
        Lang::Zh => zh,
        Lang::En => en,
        Lang::Ja => find(zh, en).map_or(en, |r| r.2),
        Lang::Ko => find(zh, en).map_or(en, |r| r.3),
    }
}

/// [`tr`] for a sentence with one `{}`, filled in with `value`.
pub fn tr1(lang: Lang, zh: &'static str, en: &'static str, value: &str) -> String {
    tr(lang, zh, en).replacen("{}", value, 1)
}

/// [`tr`] for a sentence with two values: `first` goes where it says `{1}`
/// and `second` where it says `{2}`, in whichever order the language has them.
pub fn tr2(lang: Lang, zh: &'static str, en: &'static str, first: &str, second: &str) -> String {
    let mut rest = tr(lang, zh, en);
    let mut out = String::with_capacity(rest.len() + first.len() + second.len());
    // In one pass: a value that itself reads `{2}` is not filled in again.
    while let Some(at) = rest.find('{') {
        out.push_str(&rest[..at]);
        let (value, taken) = match &rest[at..] {
            s if s.starts_with("{1}") => (first, 3),
            s if s.starts_with("{2}") => (second, 3),
            _ => ("{", 1),
        };
        out.push_str(value);
        rest = &rest[at + taken..];
    }
    out + rest
}

fn find(zh: &str, en: &str) -> Option<&'static Row> {
    static INDEX: OnceLock<HashMap<(&'static str, &'static str), &'static Row>> = OnceLock::new();
    INDEX
        .get_or_init(|| TABLE.iter().map(|r| ((r.0, r.1), r)).collect())
        .get(&(zh, en))
        .copied()
}

#[rustfmt::skip]
static TABLE: &[Row] = &[
    // ---- top bar, home page
    ("启动器设置", "Launcher settings", "ランチャー設定", "런처 설정"),
    ("选择显示的游戏", "Choose games to show", "表示するゲームを選択", "표시할 게임 선택"),
    ("显示的游戏", "Games shown", "表示するゲーム", "표시할 게임"),
    ("至少显示一个游戏", "At least one game is always shown", "ゲームは 1 つ以上表示されます", "게임은 하나 이상 표시됩니다"),
    ("窗口", "Window", "ウィンドウ", "창"),
    ("锁定窗口大小", "Lock the window size", "ウィンドウサイズを固定", "창 크기 고정"),
    ("比屏幕大", "Larger than the screen", "画面より大きいサイズです", "화면보다 큽니다"),
    ("不锁定时可以拖动窗口边缘调整大小。", "When not locked, drag the window's edges to resize it.", "固定しない場合は、ウィンドウの端をドラッグしてサイズを変更できます。", "고정하지 않으면 창 가장자리를 끌어 크기를 조절할 수 있습니다."),
    ("游戏运行或有任务进行时不能卸载", "Not while the game is running or a task is in progress", "ゲームの実行中やタスクの進行中はアンインストールできません", "게임 실행 중이거나 작업이 진행 중일 때는 제거할 수 없습니다"),
    ("卸载未完成：", "Could not uninstall completely:", "アンインストールを完了できませんでした：", "제거를 완료하지 못했습니다:"),
    ("最小化", "Minimize", "最小化", "최소화"),
    ("无法查询大小：", "Could not query the size:", "サイズを取得できませんでした：", "크기를 확인하지 못했습니다:"),
    ("连接中断，正在重试：", "No connection, retrying:", "接続が中断されました。再試行中：", "연결이 끊겼습니다. 다시 시도하는 중:"),
    ("关闭", "Close", "閉じる", "닫기"),
    ("国际服", "Global", "グローバル", "글로벌"),
    ("国服", "Mainland China", "中国本土", "중국 본토"),
    ("B 服", "Bilibili", "bilibiliサーバー", "bilibili 서버"),
    ("选择区服", "Choose a server", "サーバーを選択", "서버 선택"),
    ("已安装", "Installed", "インストール済み", "설치됨"),
    ("未装完", "Unfinished", "インストール未完了", "설치 미완료"),
    ("文件夹无法访问", "Folder unreachable", "フォルダーにアクセス不可", "폴더에 접근할 수 없음"),
    ("游戏文件夹当前无法访问", "The game folder cannot be reached right now", "現在ゲームフォルダーにアクセスできません", "현재 게임 폴더에 접근할 수 없습니다"),
    ("游戏文件夹仍然无法访问。", "The game folder still cannot be reached.", "ゲームフォルダーにはまだアクセスできません。", "게임 폴더에 아직 접근할 수 없습니다."),
    (
        "它所在的磁盘或网络位置没有连接，或暂时无法读取。接好之后请重试。",
        "The drive or network location it is on is not connected, or cannot be read right now. Connect it, then retry.",
        "フォルダーのあるドライブまたはネットワークの場所が接続されていないか、現在読み取れません。接続してから再試行してください。",
        "폴더가 있는 드라이브나 네트워크 위치가 연결되어 있지 않거나 지금은 읽을 수 없습니다. 연결한 다음 다시 시도하세요.",
    ),
    (
        "磁盘还在，但这个文件夹不在了。如果游戏被移到了别处，请重新定位；如果已经删除，请移除记录。",
        "The drive is there, but this folder is not. If the game was moved, locate it again; if it was deleted, forget this folder.",
        "ドライブはありますが、このフォルダーが見つかりません。ゲームを別の場所に移動した場合は場所を指定し直し、削除した場合は記録を削除してください。",
        "드라이브는 있지만 이 폴더가 없습니다. 게임을 다른 곳으로 옮겼다면 위치를 다시 지정하고, 삭제했다면 기록을 삭제하세요.",
    ),
    ("重新定位…", "Locate it again…", "場所を指定し直す…", "위치 다시 지정…"),
    ("移除记录", "Forget this folder", "記録を削除", "기록 삭제"),
    (
        "只移除启动器对这个文件夹的记录，不会删除任何文件。",
        "Only the launcher's record of the folder goes. No file is deleted.",
        "ランチャーが持つこのフォルダーの記録だけを削除します。ファイルは削除されません。",
        "런처에 남아 있는 이 폴더의 기록만 삭제합니다. 파일은 삭제되지 않습니다.",
    ),
    ("已移除记录，文件夹里的文件没有改动。", "The folder is forgotten. Nothing in it was touched.", "記録を削除しました。フォルダー内のファイルは変更されていません。", "기록을 삭제했습니다. 폴더 안의 파일은 변경되지 않았습니다."),
    ("已定位游戏文件夹。", "The game folder is located.", "ゲームフォルダーの場所を指定しました。", "게임 폴더 위치를 지정했습니다."),
    ("GitHub 仓库", "GitHub repository", "GitHubリポジトリ", "GitHub 저장소"),
    ("打开日志文件夹", "Open the log folder", "ログフォルダーを開く", "로그 폴더 열기"),
    ("文件已按完整大小占位。", "Its files already take up their full size.", "ファイルはすでに完全なサイズ分の容量を使っています。", "파일이 이미 전체 크기만큼 공간을 차지하고 있습니다."),
    ("放弃并删除", "Discard it", "破棄して削除", "취소하고 삭제"),
    ("下载大小（最多）", "Download (at most)", "ダウンロード（最大）", "다운로드(최대)"),
    ("放弃安装", "Discard the install", "インストールを破棄", "설치 취소"),
    ("确定要放弃安装 {}？", "Discard the unfinished install of {}?", "{} の未完了のインストールを破棄しますか？", "{}의 완료되지 않은 설치를 취소하시겠습니까?"),
    (
        "这个游戏已经在「{}」装好了，在那里可以直接游玩。这里没装完的是另一个区服。",
        "This game is installed on {} and can be played there. What is unfinished here is another server of it.",
        "このゲームは「{}」にインストール済みで、そちらでプレイできます。ここで未完了なのは別のサーバーです。",
        "이 게임은 「{}」에 이미 설치되어 있어 그쪽에서 플레이할 수 있습니다. 여기서 완료되지 않은 것은 다른 서버입니다.",
    ),
    (
        "继续的话，两边相同的文件会从已装好的区服复制，其余的下载。",
        "Going on copies the files both have from the installed server and downloads the rest.",
        "続行すると、共通のファイルはインストール済みのサーバーからコピーし、残りをダウンロードします。",
        "계속하면 공통 파일은 설치된 서버에서 복사하고 나머지는 다운로드합니다.",
    ),
    (
        "这个游戏已在「{}」安装：相同的文件会直接从那里复制，不用重新下载。",
        "This game is installed on {}: the files both have are copied from there, not downloaded.",
        "このゲームは「{}」にインストール済みです。共通のファイルはそこからコピーされ、ダウンロードされません。",
        "이 게임은 「{}」에 설치되어 있습니다. 공통 파일은 그곳에서 복사되며 다운로드하지 않습니다.",
    ),
    (
        "正在从已安装的区服复制相同的文件…",
        "copying the files another server already has…",
        "インストール済みのサーバーから同じファイルをコピー中…",
        "설치된 서버에서 같은 파일을 복사하는 중…",
    ),
    ("缺少 bilibili 登录组件，请先修复游戏。", "The Bilibili sign-in component is missing: repair the game first.", "bilibiliのログインコンポーネントがありません。先にゲームを修復してください。", "bilibili 로그인 구성 요소가 없습니다. 먼저 게임을 복구하세요."),
    ("新版本", "Update", "新バージョン", "새 버전"),
    ("打开启动器设置里的更新", "Open the update in the launcher settings", "ランチャー設定のアップデートを開きます", "런처 설정의 업데이트를 엽니다"),
    ("无法连接到服务器", "Could not reach the server", "サーバーに接続できません", "서버에 연결할 수 없습니다"),
    ("重试", "Retry", "再試行", "다시 시도"),
    ("活动", "Events", "イベント", "이벤트"),
    ("公告", "Notices", "お知らせ", "공지"),
    ("资讯", "News", "ニュース", "소식"),

    // ---- play card
    ("预下载结束或取消后才能更新", "Update once the pre-download has ended or been cancelled", "事前ダウンロードが終了するか、キャンセルするとアップデートできます", "사전 다운로드가 끝나거나 취소한 뒤에 업데이트할 수 있습니다"),
    ("暂未开放下载", "Not available yet", "まだダウンロードできません", "아직 다운로드할 수 없습니다"),
    ("尚未安装", "Not installed", "未インストール", "설치되지 않음"),
    ("下载未完成", "Download unfinished", "ダウンロード未完了", "다운로드 미완료"),
    ("发现已有游戏文件，需要校验后导入", "Existing files found; verification needed", "既存のゲームファイルが見つかりました。検証してからインポートする必要があります", "기존 게임 파일을 찾았습니다. 검증한 뒤 가져와야 합니다"),
    ("已安装版本", "Installed version", "インストール済みバージョン", "설치된 버전"),
    ("有新版本", "Update available", "アップデートあり", "업데이트 있음"),
    ("游戏时长", "Played", "プレイ時間", "플레이 시간"),
    ("预下载已完成", "pre-download ready", "事前ダウンロード完了", "사전 다운로드 완료"),
    ("预下载", "Pre-download", "事前ダウンロード", "사전 다운로드"),
    ("游戏运行中", "Running", "ゲーム実行中", "게임 실행 중"),
    ("暂不可用", "Unavailable", "利用不可", "사용 불가"),
    ("安装游戏", "Install", "ゲームをインストール", "게임 설치"),
    ("继续下载", "Resume", "ダウンロードを再開", "다운로드 재개"),
    ("校验并导入", "Verify & import", "検証してインポート", "검증 후 가져오기"),
    ("开始游戏", "Start Game", "ゲーム開始", "게임 시작"),
    ("更新游戏", "Update", "アップデート", "업데이트"),
    ("游戏设置", "Game settings", "ゲーム設定", "게임 설정"),

    // ---- running task
    ("安装", "Installing", "インストール", "설치"),
    ("更新", "Updating", "アップデート", "업데이트"),
    ("校验修复", "Repairing", "検証と修復", "검증 및 복구"),
    ("移动", "Moving", "移動", "이동"),
    ("正在准备…", "preparing…", "準備中…", "준비 중…"),
    ("正在获取文件清单…", "fetching manifests…", "ファイルリストを取得中…", "파일 목록을 가져오는 중…"),
    ("正在校验本地文件…", "checking local files…", "ローカルファイルを検証中…", "로컬 파일 검증 중…"),
    ("已暂停", "paused", "一時停止中", "일시 정지됨"),
    ("预下载中", "Pre-downloading", "事前ダウンロード中", "사전 다운로드 중"),
    ("正在复制到新位置", "Copying to the new folder", "新しい場所にコピー中", "새 위치로 복사 중"),
    ("下载中", "downloading", "ダウンロード中", "다운로드 중"),
    ("剩余", "ETA", "残り", "남은 시간"),
    ("连接", "Conns", "接続数", "연결 수"),
    ("CDN 节点", "CDN edges", "CDN ノード", "CDN 노드"),
    ("写盘", "Disk", "ディスク書き込み", "디스크 쓰기"),
    ("重试", "Retries", "再試行回数", "재시도 횟수"),
    ("正在收尾…", "finishing…", "仕上げ中…", "마무리 중…"),
    ("{}失败", "{} failed", "{}に失敗しました", "{} 실패"),
    ("关闭", "Dismiss", "閉じる", "닫기"),
    ("继续", "Resume", "再開", "재개"),
    ("暂停", "Pause", "一時停止", "일시 정지"),
    ("取消", "Cancel", "キャンセル", "취소"),
    ("已下载的部分会保留，下次可继续", "Downloaded data is kept and can be resumed", "ダウンロード済みのデータは保持され、次回は続きから再開できます", "다운로드한 데이터는 유지되며 다음에 이어서 받을 수 있습니다"),
    ("已完成", "finished", "完了", "완료"),

    // ---- how a task ended, said on whatever page is open
    ("{} 安装完成，可以开始游戏了", "{} is installed and ready to play", "{} のインストールが完了しました。ゲームを開始できます", "{} 설치가 완료되었습니다. 게임을 시작할 수 있습니다"),
    ("{} 更新完成，可以开始游戏了", "{} is updated and ready to play", "{} のアップデートが完了しました。ゲームを開始できます", "{} 업데이트가 완료되었습니다. 게임을 시작할 수 있습니다"),
    ("{} 校验完成，游戏文件完整", "{}: verification finished, the game files are whole", "{} の検証が完了しました。ゲームファイルに問題はありません", "{} 검증이 완료되었습니다. 게임 파일에 문제가 없습니다"),
    ("{} 预下载完成", "{}: pre-download finished", "{} の事前ダウンロードが完了しました", "{} 사전 다운로드가 완료되었습니다"),
    ("{} 已移动到新位置", "{} was moved to its new folder", "{} を新しい場所に移動しました", "{}: 새 위치로 이동했습니다"),
    ("{} 安装失败。点左侧它的图标查看原因。", "Installing {} failed. Click its icon on the left to see why.", "{} のインストールに失敗しました。左のアイコンをクリックして原因を確認してください。", "{} 설치에 실패했습니다. 왼쪽 아이콘을 클릭해 원인을 확인하세요."),
    ("{} 更新失败。点左侧它的图标查看原因。", "Updating {} failed. Click its icon on the left to see why.", "{} のアップデートに失敗しました。左のアイコンをクリックして原因を確認してください。", "{} 업데이트에 실패했습니다. 왼쪽 아이콘을 클릭해 원인을 확인하세요."),
    ("{} 校验修复失败。点左侧它的图标查看原因。", "Repairing {} failed. Click its icon on the left to see why.", "{} の検証と修復に失敗しました。左のアイコンをクリックして原因を確認してください。", "{} 검증 및 복구에 실패했습니다. 왼쪽 아이콘을 클릭해 원인을 확인하세요."),
    ("{} 预下载失败。点左侧它的图标查看原因。", "The pre-download of {} failed. Click its icon on the left to see why.", "{} の事前ダウンロードに失敗しました。左のアイコンをクリックして原因を確認してください。", "{} 사전 다운로드에 실패했습니다. 왼쪽 아이콘을 클릭해 원인을 확인하세요."),
    ("{} 移动失败。点左侧它的图标查看原因。", "Moving {} failed. Click its icon on the left to see why.", "{} の移動に失敗しました。左のアイコンをクリックして原因を確認してください。", "{} 이동에 실패했습니다. 왼쪽 아이콘을 클릭해 원인을 확인하세요."),

    // ---- why a task failed, and what to do about it
    (
        "磁盘空间不足：需要 {1}，目前可用 {2}。请清理这个磁盘，或换一个空间更大的磁盘，然后重试。",
        "Not enough disk space: {1} needed, {2} free. Free up space on this drive, or use a drive with more room, then retry.",
        "ディスクの空き容量が足りません。必要な容量は {1}、現在の空き容量は {2} です。このドライブの空きを増やすか、空き容量の多いドライブを選んでから再試行してください。",
        "디스크 공간이 부족합니다. 필요한 공간은 {1}, 현재 사용 가능한 공간은 {2}입니다. 이 드라이브의 공간을 확보하거나 여유 공간이 더 많은 드라이브를 선택한 뒤 다시 시도하세요.",
    ),
    (
        "磁盘已满，文件写不进去。请清理这个磁盘，然后重试；已下载的部分会保留。",
        "The disk is full, so a file could not be written. Free up space on this drive, then retry; what was downloaded is kept.",
        "ディスクがいっぱいで、ファイルを書き込めませんでした。このドライブの空きを増やしてから再試行してください。ダウンロード済みのデータは保持されます。",
        "디스크가 가득 차서 파일을 쓸 수 없습니다. 이 드라이브의 공간을 확보한 뒤 다시 시도하세요. 다운로드한 데이터는 유지됩니다.",
    ),
    (
        "有文件正被其他程序占用。请关闭游戏和可能打开了游戏文件夹的程序（杀毒软件扫描、备份、其他启动器），然后重试。",
        "A file is in use by another program. Close the game and anything that may have its folder open (a virus scan, a backup, another launcher), then retry.",
        "ファイルが別のプログラムで使用中です。ゲームと、ゲームフォルダーを開いている可能性のあるプログラム（ウイルススキャン、バックアップ、他のランチャー）を閉じてから再試行してください。",
        "파일을 다른 프로그램이 사용하고 있습니다. 게임과 게임 폴더를 열고 있을 수 있는 프로그램(바이러스 검사, 백업, 다른 런처)을 닫은 뒤 다시 시도하세요.",
    ),
    (
        "Windows 拒绝了对游戏文件夹的写入。请确认游戏没有在运行、文件不是只读，并且杀毒软件或“受控文件夹访问”没有拦截启动器，然后重试。",
        "Windows refused a write to the game folder. Check that the game is not running, that the files are not read-only and that no virus scanner or Controlled folder access is blocking the launcher, then retry.",
        "Windows がゲームフォルダーへの書き込みを拒否しました。ゲームが実行中でないこと、ファイルが読み取り専用でないこと、ウイルス対策ソフトや「コントロールされたフォルダー アクセス」がランチャーをブロックしていないことを確認してから再試行してください。",
        "Windows가 게임 폴더에 쓰는 것을 거부했습니다. 게임이 실행 중이 아닌지, 파일이 읽기 전용이 아닌지, 백신 프로그램이나 '제어된 폴더 액세스'가 런처를 차단하고 있지 않은지 확인한 뒤 다시 시도하세요.",
    ),
    (
        "这个文件夹需要管理员权限才能写入，而 Windows 的权限提示被拒绝了。请重试并在提示中选择“是”，或者换一个不需要管理员权限的文件夹（例如 Program Files 之外的位置）。",
        "This folder takes administrator permission to write to, and the Windows prompt was declined. Retry and choose Yes at the prompt, or pick a folder that needs no such permission (one outside Program Files).",
        "このフォルダーへの書き込みには管理者権限が必要ですが、Windows の確認画面で拒否されました。再試行して確認画面で「はい」を選ぶか、管理者権限の要らないフォルダー（Program Files 以外）を選んでください。",
        "이 폴더에 쓰려면 관리자 권한이 필요한데 Windows 확인 창에서 거부되었습니다. 다시 시도해 확인 창에서 '예'를 선택하거나, 관리자 권한이 필요 없는 폴더(Program Files 밖)를 선택하세요.",
    ),
    (
        "连接不上下载服务器。请检查网络连接，以及代理、VPN 或防火墙的设置，然后重试。",
        "The download server could not be reached. Check the network connection, and any proxy, VPN or firewall, then retry.",
        "ダウンロードサーバーに接続できませんでした。ネットワーク接続と、プロキシ・VPN・ファイアウォールの設定を確認してから再試行してください。",
        "다운로드 서버에 연결할 수 없습니다. 네트워크 연결과 프록시, VPN, 방화벽 설정을 확인한 뒤 다시 시도하세요.",
    ),
    (
        "另一个启动器进程正在处理这个游戏文件夹。请等它完成，或关闭那个启动器，然后重试。",
        "Another launcher process is at work in this game folder. Wait for it to finish, or close that launcher, then retry.",
        "別のランチャーのプロセスがこのゲームフォルダーで作業中です。完了するのを待つか、そのランチャーを閉じてから再試行してください。",
        "다른 런처 프로세스가 이 게임 폴더에서 작업 중입니다. 작업이 끝날 때까지 기다리거나 해당 런처를 닫은 뒤 다시 시도하세요.",
    ),

    // ---- locating and installing a game
    ("该目录下没有找到 {}", "This folder does not contain {}", "このフォルダーに {} が見つかりません", "이 폴더에서 {} 파일을 찾을 수 없습니다"),
    ("已定位。点击“校验并导入”完成接管", "Located. Click \"Verify & import\" to finish", "場所を指定しました。「検証してインポート」をクリックするとインポートが完了します", "위치를 지정했습니다. '검증 후 가져오기'를 클릭하면 가져오기가 완료됩니다"),
    ("安装 {}", "Install {}", "{} をインストール", "{} 설치"),
    ("安装位置", "Install location", "インストール先", "설치 위치"),
    ("浏览…", "Browse…", "参照…", "찾아보기…"),
    ("语音包", "Voice-over packs", "ボイスパック", "음성 팩"),
    ("中文", "Chinese", "中国語", "중국어"),
    ("英语", "English", "英語", "영어"),
    ("日语", "Japanese", "日本語", "일본어"),
    ("韩语", "Korean", "韓国語", "한국어"),
    ("游戏语言", "Game language", "ゲーム言語", "게임 언어"),
    ("游戏默认", "Game default", "ゲームの既定値", "게임 기본값"),
    ("文本", "Text", "テキスト", "텍스트"),
    ("语音", "Voice", "ボイス", "음성"),
    ("写入游戏自己的设置。从未运行过的游戏要在首次启动之后才会切换。", "Written to the game's own settings. A game that has never run switches after its first start.", "ゲーム本体の設定に書き込みます。一度も起動していないゲームは、初回起動の後に切り替わります。", "게임 자체 설정에 기록됩니다. 한 번도 실행하지 않은 게임은 첫 실행 이후에 전환됩니다."),
    ("下载大小", "Download", "ダウンロードサイズ", "다운로드 크기"),
    ("安装后占用", "Installed size", "インストール後のサイズ", "설치 후 크기"),
    ("磁盘可用空间", "Free space", "ディスクの空き容量", "디스크 여유 공간"),
    ("正在查询大小…", "Querying size…", "サイズを確認中…", "크기 확인 중…"),
    ("开始安装", "Install", "インストール開始", "설치 시작"),

    // ---- moving a game
    ("移动 {}", "Move {}", "{} を移動", "{} 이동"),
    ("当前位置", "Current location", "現在の場所", "현재 위치"),
    ("新位置", "New location", "新しい場所", "새 위치"),
    ("请填写完整路径", "Enter a full path", "フルパスを入力してください", "전체 경로를 입력하세요"),
    ("新位置不能在当前位置里面，也不能包含它", "The new folder cannot be inside the current one, or contain it", "新しい場所には、現在の場所の中にあるフォルダーや、現在の場所を含むフォルダーは指定できません", "새 위치는 현재 위치 안에 있는 폴더이거나 현재 위치를 포함하는 폴더일 수 없습니다"),
    ("该文件夹已存在并且不是空的", "That folder already exists and is not empty", "そのフォルダーは既に存在し、空ではありません", "해당 폴더가 이미 있으며 비어 있지 않습니다"),
    ("同一个磁盘内移动，几乎立刻完成。", "Same drive: the move is almost instant.", "同じドライブ内での移動は、ほぼ一瞬で完了します。", "같은 드라이브 안에서의 이동은 거의 즉시 완료됩니다."),
    ("移到另一个磁盘需要复制全部文件，复制完成并核对后才会删除原来的文件；中途取消不会影响现有安装。", "Another drive: every file is copied and checked before the original is deleted. Cancelling leaves the current installation as it is.", "別のドライブへ移動する場合は、すべてのファイルをコピーし、コピーの完了と確認の後に元のファイルを削除します。途中でキャンセルしても、現在のインストールには影響しません。", "다른 드라이브로 이동할 때는 모든 파일을 복사하고, 복사가 끝나고 확인을 마친 뒤에 원본 파일을 삭제합니다. 도중에 취소해도 현재 설치에는 영향이 없습니다."),
    ("移动", "Move", "移動", "이동"),

    // ---- uninstalling
    ("确认卸载", "Confirm uninstall", "アンインストールの確認", "제거 확인"),
    ("确定要卸载 {}？", "Uninstall {}?", "{} をアンインストールしますか？", "{}을(를) 제거하시겠습니까?"),
    ("将删除本启动器安装的全部游戏文件，此操作无法撤销。", "All game files installed by this launcher will be deleted. This cannot be undone.", "このランチャーでインストールしたゲームファイルがすべて削除されます。この操作は元に戻せません。", "이 런처로 설치한 게임 파일이 모두 삭제됩니다. 이 작업은 되돌릴 수 없습니다."),
    ("卸载", "Uninstall", "アンインストール", "제거"),
    ("卸载启动器", "Uninstall the launcher", "ランチャーをアンインストール", "런처 제거"),
    ("将删除启动器程序和它的快捷方式，然后退出。", "The launcher and its shortcuts are removed, then it exits.", "ランチャー本体とそのショートカットを削除してから終了します。", "런처 프로그램과 바로 가기를 삭제한 뒤 종료합니다."),
    ("已安装的游戏和启动器的设置会保留。", "Installed games and the launcher's settings are kept.", "インストール済みのゲームとランチャーの設定は残ります。", "설치된 게임과 런처 설정은 유지됩니다."),

    // ---- game settings page
    ("返回", "Back", "戻る", "뒤로"),
    ("请先选择一个游戏", "Select a game first", "先にゲームを選択してください", "먼저 게임을 선택하세요"),
    ("安装", "Installation", "インストール", "설치"),
    ("位置", "Location", "場所", "위치"),
    ("已安装版本", "Installed", "インストール済みバージョン", "설치된 버전"),
    ("最新版本", "Latest", "最新バージョン", "최신 버전"),
    ("打开游戏目录", "Open folder", "ゲームフォルダーを開く", "게임 폴더 열기"),
    ("打开截图目录", "Screenshots", "スクリーンショットフォルダーを開く", "스크린샷 폴더 열기"),
    ("还没有截图", "No screenshots yet", "スクリーンショットはまだありません", "아직 스크린샷이 없습니다"),
    ("校验并修复文件", "Verify & repair", "ファイルを検証して修復", "파일 검증 및 복구"),
    ("移动位置…", "Move…", "別の場所に移動…", "위치 이동…"),
    ("游戏运行或有任务进行时不能校验修复", "Not while the game is running or a task is in progress", "ゲームの実行中やタスクの進行中は検証・修復できません", "게임이 실행 중이거나 작업이 진행 중일 때는 검증 및 복구할 수 없습니다"),
    ("游戏运行或有任务进行时不能移动", "Not while the game is running or a task is in progress", "ゲームの実行中やタスクの進行中は移動できません", "게임이 실행 중이거나 작업이 진행 중일 때는 이동할 수 없습니다"),
    ("尚未安装。", "Not installed.", "まだインストールされていません。", "아직 설치되지 않았습니다."),
    ("定位已安装的游戏", "Locate existing install", "インストール済みのゲームの場所を指定", "설치된 게임 위치 지정"),
    ("语音包选择已更改", "Voice-over selection changed", "ボイスパックの選択が変更されました", "음성 팩 선택이 변경되었습니다"),
    ("应用更改", "Apply", "変更を適用", "변경 사항 적용"),
    ("启动选项", "Launch options", "起動オプション", "실행 옵션"),
    ("自定义分辨率", "Custom resolution", "カスタム解像度", "사용자 지정 해상도"),
    ("全屏", "Fullscreen", "フルスクリーン", "전체 화면"),
    ("无边框窗口", "Borderless window", "ボーダーレスウィンドウ", "테두리 없는 창"),
    ("附加启动参数", "Extra arguments", "追加の起動引数", "추가 실행 인수"),
    ("游戏时长", "Playtime", "プレイ時間", "플레이 시간"),
    ("重置时长", "Reset playtime", "プレイ時間をリセット", "플레이 시간 초기화"),

    // ---- in-game settings
    ("游戏内设置", "In-game settings", "ゲーム内設定", "게임 내 설정"),
    ("还没有找到这个游戏保存的设置。请先启动一次游戏并打开它的设置界面，然后重新读取。", "No saved settings found for this game yet. Start the game once, open its settings, then reload.", "このゲームが保存した設定がまだ見つかりません。ゲームを一度起動して設定画面を開いてから、再読み込みしてください。", "이 게임이 저장한 설정을 아직 찾지 못했습니다. 게임을 한 번 실행해 설정 화면을 연 다음 다시 불러오세요."),
    ("重新读取", "Reload", "再読み込み", "다시 불러오기"),
    ("语言", "Language", "言語", "언어"),
    ("显示", "Display", "画面", "화면"),
    ("画质", "Graphics", "グラフィック", "그래픽"),
    ("音量", "Volume", "音量", "음량"),
    ("语音语言需要已安装对应的语音包（在上面的“语音包”里添加）。", "The voice language needs its voice pack installed (add it under Voice-over packs above).", "ボイス言語を使うには、対応するボイスパックがインストールされている必要があります（上の「ボイスパック」で追加できます）。", "음성 언어를 사용하려면 해당 음성 팩이 설치되어 있어야 합니다(위의 '음성 팩'에서 추가할 수 있습니다)."),
    ("游戏还没有保存过画质或音量设置：在游戏里调整一次并保存后，对应的选项才会出现在这里。", "The game has not saved graphics or volume settings yet: change them once in game and the options appear here.", "ゲームがまだグラフィックや音量の設定を保存していません。ゲーム内で一度変更して保存すると、該当する項目がここに表示されます。", "게임이 아직 그래픽 또는 음량 설정을 저장하지 않았습니다. 게임에서 한 번 변경해 저장하면 해당 항목이 여기에 표시됩니다."),
    ("保存到游戏", "Save to game", "ゲームに保存", "게임에 저장"),
    ("游戏正在运行：退出游戏后再保存，否则游戏退出时会把这些设置写回去。", "The game is running: save after it exits, or it will write its own settings back when it closes.", "ゲームが実行中です。ゲームを終了してから保存してください。実行中に保存しても、ゲームの終了時に元の設定で上書きされます。", "게임이 실행 중입니다. 게임을 종료한 뒤에 저장하세요. 실행 중에 저장하면 게임이 종료될 때 원래 설정으로 덮어쓰입니다."),
    ("绝区零的画质设置保存在加密文件里，这里只能改分辨率和全屏。修改前的原始值会备份到启动器数据目录的 backups 文件夹。", "Zenless Zone Zero keeps its graphics settings in an encrypted file, so only resolution and fullscreen can be changed here. Original values are backed up to the backups folder in the launcher's data folder.", "ゼンレスゾーンゼロのグラフィック設定は暗号化されたファイルに保存されているため、ここで変更できるのは解像度とフルスクリーンだけです。変更前の値は、ランチャーのデータフォルダー内の backups フォルダーにバックアップされます。", "젠레스 존 제로의 그래픽 설정은 암호화된 파일에 저장되므로 여기서는 해상도와 전체 화면만 변경할 수 있습니다. 변경 전의 원래 값은 런처 데이터 폴더의 backups 폴더에 백업됩니다."),
    ("下次启动游戏时生效。修改前的原始值会备份到启动器数据目录的 backups 文件夹。", "Takes effect the next time the game starts. Original values are backed up to the backups folder in the launcher's data folder.", "次回のゲーム起動時に反映されます。変更前の値は、ランチャーのデータフォルダー内の backups フォルダーにバックアップされます。", "다음에 게임을 실행할 때 적용됩니다. 변경 전의 원래 값은 런처 데이터 폴더의 backups 폴더에 백업됩니다."),
    ("已保存设置：", "Settings saved:", "保存した設定の数:", "저장한 설정 수:"),
    ("保存失败：", "Could not save:", "保存に失敗しました:", "저장하지 못했습니다:"),

    // ---- launcher settings page
    ("下载", "Downloads", "ダウンロード", "다운로드"),
    ("最大连接数", "Max connections", "最大接続数", "최대 연결 수"),
    ("自适应并发", "Adaptive concurrency", "接続数の自動調整", "연결 수 자동 조절"),
    ("自动寻找跑满带宽所需的连接数", "Adjust connections automatically to use the available bandwidth", "回線の帯域を使い切るのに必要な接続数を自動で探します", "대역폭을 최대한 활용하는 데 필요한 연결 수를 자동으로 찾습니다"),
    ("限速", "Speed limit", "速度制限", "속도 제한"),
    ("0 = 不限速", "0 = unlimited", "0 = 無制限", "0 = 제한 없음"),
    ("下载缓冲内存上限", "Download buffer memory", "ダウンロードバッファのメモリ上限", "다운로드 버퍼 메모리 상한"),
    ("连接数和限速对正在进行的下载立即生效。", "Connection and speed settings apply to running downloads immediately.", "接続数と速度制限は、進行中のダウンロードにもすぐに反映されます。", "연결 수와 속도 제한은 진행 중인 다운로드에도 즉시 적용됩니다."),
    ("行为", "Behaviour", "動作", "동작"),
    ("启动游戏后最小化启动器", "Minimize the launcher when a game starts", "ゲームの起動後にランチャーを最小化する", "게임 실행 후 런처 최소화"),
    ("播放游戏的动态背景视频", "Play the game's video wallpaper", "ゲームの動画背景を再生する", "게임의 동영상 배경 재생"),
    ("只在主页播放；窗口不在前台、游戏运行或隐藏到托盘时自动停止。关闭后显示静态背景图。", "Plays on the home page only, and stops while the window is in the background, a game runs or the launcher is in the tray. Off: the still wallpaper.", "ホーム画面でのみ再生され、ウィンドウが非アクティブの間、ゲームの実行中、タスクトレイに格納している間は自動的に停止します。オフにすると静止画の背景が表示されます。", "홈 화면에서만 재생되며, 창이 비활성 상태이거나 게임이 실행 중이거나 트레이에 숨겨져 있는 동안에는 자동으로 멈춥니다. 끄면 정지 이미지 배경이 표시됩니다."),
    ("关闭窗口时隐藏到托盘，下载在后台继续", "Closing the window hides it to the tray; downloads keep running", "ウィンドウを閉じるとタスクトレイに格納し、ダウンロードをバックグラウンドで続ける", "창을 닫으면 트레이로 숨기고 다운로드는 백그라운드에서 계속"),
    ("动态背景视频需要“媒体功能包”，而这个版本的 Windows（N 或 KN 版）没有自带它，因此只显示静态背景图。可以在 Windows 设置的“可选功能”里添加。", "Video wallpapers need the Media Feature Pack, which this edition of Windows (N or KN) comes without, so the still wallpaper is shown. It can be added under Optional features in the settings of Windows.", "動画背景には「メディア機能パック」が必要ですが、このエディションの Windows（N または KN）には含まれていないため、静止画の背景を表示しています。Windows の設定の「オプション機能」から追加できます。", "동영상 배경에는 '미디어 기능 팩'이 필요하지만, 이 Windows 에디션(N 또는 KN)에는 포함되어 있지 않아 정지 이미지 배경을 표시합니다. Windows 설정의 '선택적 기능'에서 추가할 수 있습니다."),
    ("这台电脑的显卡不支持硬件解码这种视频（VP9），因此只显示静态背景图：改用处理器解码会一直占用半个核心。", "This PC's graphics card cannot decode these videos (VP9), so the still wallpaper is shown: decoding them on the processor would keep half a core busy.", "この PC のグラフィックカードはこの動画（VP9）をハードウェアでデコードできないため、静止画の背景を表示しています。プロセッサでデコードすると、コアの半分を使い続けることになります。", "이 PC의 그래픽 카드는 이 동영상(VP9)을 하드웨어로 디코딩할 수 없어 정지 이미지 배경을 표시합니다. 프로세서로 디코딩하면 코어 절반을 계속 쓰게 됩니다."),
    ("这台电脑的显卡虽然列出了这种视频（VP9）的解码能力，解码出的画面却没有留在显卡上，因此只显示静态背景图：把每一帧读回再传上去，对背景来说开销太大。", "This PC's graphics card lists a decoder for these videos (VP9), but the frames it decodes do not stay on the card, so the still wallpaper is shown: reading every frame back and sending it up again would cost too much for a background.", "この PC のグラフィックカードはこの動画（VP9）のデコーダーを備えていると応答しますが、デコードしたフレームがカード上に残らないため、静止画の背景を表示しています。フレームを 1 枚ずつ読み戻して送り直すのは、背景としては負荷が大きすぎます。", "이 PC의 그래픽 카드는 이 동영상(VP9)의 디코더가 있다고 알려 주지만 디코딩한 프레임이 카드에 남지 않아 정지 이미지 배경을 표시합니다. 프레임을 하나씩 읽어 와 다시 올려 보내는 것은 배경으로는 부담이 너무 큽니다."),
    ("在托盘或最小化时，游戏有新版本或开放预下载时通知我", "While in the tray or minimized, notify me of new game versions and pre-downloads", "タスクトレイに格納中または最小化中に、ゲームの新バージョンや事前ダウンロードの開始を通知する", "트레이에 있거나 최소화된 동안 게임의 새 버전과 사전 다운로드를 알림"),
    ("启动器每半小时询问一次已安装游戏的版本，有新版本、预下载开放或启动器自身有更新时，在托盘弹出一次通知。关闭后，隐藏期间不再询问。", "Every half hour the launcher asks for the versions of the installed games, and says once, in a tray notification, when one has a new version, a pre-download has opened or the launcher itself has an update. Off: nothing is asked while the window is away.", "ランチャーは 30 分ごとにインストール済みゲームのバージョンを確認し、新バージョンの公開、事前ダウンロードの開始、ランチャー自体のアップデートがあったときに、タスクトレイの通知で一度だけお知らせします。オフにすると、ウィンドウがない間は確認しません。", "런처는 30분마다 설치된 게임의 버전을 확인하고, 새 버전이 나왔거나 사전 다운로드가 열렸거나 런처 자체에 업데이트가 있으면 트레이 알림으로 한 번 알려 줍니다. 끄면 창이 없는 동안에는 확인하지 않습니다."),
    ("默认安装目录", "Default install folder", "既定のインストールフォルダー", "기본 설치 폴더"),
    ("更改…", "Change…", "変更…", "변경…"),
    ("恢复默认", "Reset to default", "既定値に戻す", "기본값으로 복원"),
    ("每个游戏按“游戏\\区服”装在此目录下，例如", "Each game goes in <game>\\<server> below it, for example", "各ゲームはこのフォルダー内の「ゲーム\\サーバー」にインストールされます。例:", "각 게임은 이 폴더 아래의 '게임\\서버'에 설치됩니다. 예:"),
    ("Program Files 这类目录首次安装时会请求一次管理员权限；已安装的游戏不会移动。", "Installing to Program Files may ask for administrator permission once. Installed games stay in place.", "Program Files のようなフォルダーでは、初回インストール時に一度だけ管理者権限を求められます。インストール済みのゲームは移動されません。", "Program Files 같은 폴더에서는 처음 설치할 때 관리자 권한을 한 번 요청합니다. 이미 설치된 게임은 이동되지 않습니다."),
    ("缓存", "Cache", "キャッシュ", "캐시"),
    ("清除图片和视频缓存", "Clear image and video cache", "画像と動画のキャッシュを消去", "이미지 및 동영상 캐시 지우기"),
    ("已清除", "Cleared", "消去しました", "지웠습니다"),
    ("关于", "About", "バージョン情報", "정보"),
    ("正在检查更新…", "Checking for updates…", "アップデートを確認中…", "업데이트 확인 중…"),
    ("正在下载", "Downloading", "ダウンロード中", "다운로드 중"),
    ("检查更新", "Check for updates", "アップデートを確認", "업데이트 확인"),
    ("更新到 {} 并重启", "Update to {} and restart", "{} にアップデートして再起動", "{} 버전으로 업데이트하고 다시 시작"),
    ("有游戏正在移动，移动完成后才能更新启动器。", "A game is being moved: the launcher can be updated once that has finished.", "ゲームを移動中です。移動が完了してからランチャーをアップデートできます。", "게임을 이동하는 중입니다. 이동이 끝난 뒤에 런처를 업데이트할 수 있습니다."),
    ("正在进行的下载或校验会暂停片刻，重启后自动继续。", "Downloads and repairs under way pause for a moment and go on by themselves after the restart.", "進行中のダウンロードや検証は一時的に止まり、再起動後に自動で再開されます。", "진행 중인 다운로드와 검증은 잠시 멈췄다가 다시 시작한 뒤 자동으로 이어집니다."),
    ("更新内容", "What's new", "更新内容", "업데이트 내용"),
    ("已是最新版本", "Up to date", "最新バージョンです", "최신 버전입니다"),
    ("启动时检查更新", "Check for updates at startup", "起動時にアップデートを確認する", "시작할 때 업데이트 확인"),
    ("启动器安装位置", "Launcher location", "ランチャーのインストール先", "런처 설치 위치"),
    ("打开安装目录", "Open folder", "インストールフォルダーを開く", "설치 폴더 열기"),
    ("卸载启动器", "Uninstall launcher", "ランチャーをアンインストール", "런처 제거"),
    ("启动器所在的文件夹目前不需要管理员权限就能修改。设为仅管理员可改之后，每次更新启动器会请求一次管理员权限。", "The launcher's folder can be changed without administrator rights at present. Once it is protected, each launcher update asks for administrator permission.", "ランチャーのフォルダーは現在、管理者権限がなくても変更できます。保護すると、ランチャーを更新するたびに管理者権限を求められます。", "런처 폴더는 현재 관리자 권한 없이도 변경할 수 있습니다. 보호하면 런처를 업데이트할 때마다 관리자 권한을 요청합니다."),
    ("设为仅管理员可改", "Protect the folder", "フォルダーを保護", "폴더 보호"),
    ("启动器文件夹已设为仅管理员可修改。", "The launcher's folder now takes administrator rights to change.", "ランチャーのフォルダーの変更に管理者権限が必要になりました。", "이제 런처 폴더를 변경하려면 관리자 권한이 필요합니다."),
    ("非官方的第三方启动器，与米哈游 / HoYoverse 无关联。", "Unofficial third-party launcher, not affiliated with miHoYo / HoYoverse.", "非公式のサードパーティ製ランチャーです。miHoYo / HoYoverse とは関係ありません。", "비공식 서드파티 런처이며 miHoYo / HoYoverse와는 관련이 없습니다."),

    // ---- messages from background work
    ("该游戏暂无可下载版本", "This game has no downloadable build right now", "このゲームには現在ダウンロードできるバージョンがありません", "이 게임은 현재 다운로드할 수 있는 버전이 없습니다"),
    ("尚未设置安装目录", "Install folder is not set", "インストール先が設定されていません", "설치 폴더가 설정되지 않았습니다"),
    ("已卸载", "Uninstalled", "アンインストールしました", "제거했습니다"),

    // ---- the launcher's own installer
    ("正在安装…", "Installing…", "インストール中…", "설치 중…"),
    ("安装", "Install", "インストール", "설치"),
    ("首次运行需要先安装启动器。之后再打开这个文件会直接启动已安装的版本，版本更新时自动覆盖安装。", "The launcher is installed on first run. Opening this file again starts the installed copy, and updates it when this one is newer.", "初回起動時にランチャーをインストールします。次回以降にこのファイルを開くとインストール済みのランチャーが起動し、このファイルのほうが新しいバージョンの場合は自動的に上書きインストールされます。", "처음 실행할 때 런처를 설치합니다. 이후 이 파일을 다시 열면 설치된 런처가 실행되며, 이 파일의 버전이 더 새로우면 자동으로 덮어써서 설치합니다."),
    ("创建桌面快捷方式", "Create a desktop shortcut", "デスクトップにショートカットを作成", "바탕 화면에 바로 가기 만들기"),
    ("添加到开始菜单", "Add to the Start menu", "スタートメニューに追加", "시작 메뉴에 추가"),
    ("安装到 Program Files 需要管理员权限，之后每次更新启动器也会请求一次。游戏默认装在此目录下的 Games 文件夹。", "Installing to Program Files asks for administrator permission, and so does each launcher update after that. Games go in the Games folder below it by default.", "Program Files へのインストールには管理者権限が必要で、その後ランチャーを更新するたびにも求められます。ゲームは既定でこのフォルダー内の Games フォルダーにインストールされます。", "Program Files에 설치하려면 관리자 권한이 필요하며, 이후 런처를 업데이트할 때마다 다시 요청합니다. 게임은 기본적으로 이 폴더 아래의 Games 폴더에 설치됩니다."),
    ("无法更新已安装的启动器，将启动现有版本 {}。", "Could not update the installed launcher; starting version {} instead.", "インストール済みのランチャーをアップデートできませんでした。既存のバージョン {} を起動します。", "설치된 런처를 업데이트하지 못했습니다. 기존 버전({})을 실행합니다."),
    ("在 {} 中找不到可用的字体文件，无法显示界面。", "No usable font file was found in {}, so the interface cannot be shown.", "{} に使用できるフォントファイルが見つからないため、画面を表示できません。", "{}에서 사용할 수 있는 글꼴 파일을 찾을 수 없어 화면을 표시할 수 없습니다."),
    ("要卸载 hoyoMI Launcher 吗？", "Uninstall hoyoMI Launcher?", "hoyoMI Launcher をアンインストールしますか？", "hoyoMI Launcher를 제거하시겠습니까?"),
    ("启动器仍在运行，请先退出它，再重新卸载。", "The launcher is still running. Close it, then uninstall again.", "ランチャーがまだ実行中です。終了してから、もう一度アンインストールしてください。", "런처가 아직 실행 중입니다. 종료한 뒤 다시 제거해 주세요."),
    ("这个 hoyomi.exe 不是已安装的启动器，没有可以卸载的内容。", "This hoyomi.exe is not an installed launcher: there is nothing to uninstall.", "この hoyomi.exe はインストールされたランチャーではないため、アンインストールするものはありません。", "이 hoyomi.exe는 설치된 런처가 아니므로 제거할 것이 없습니다."),
    ("卸载启动器需要管理员权限，但权限请求被拒绝了。没有删除任何内容。", "Uninstalling the launcher needs administrator permission, and the prompt was declined. Nothing was removed.", "ランチャーのアンインストールには管理者権限が必要ですが、確認画面で拒否されました。何も削除されていません。", "런처를 제거하려면 관리자 권한이 필요하지만, 권한 요청이 거부되었습니다. 아무것도 삭제되지 않았습니다."),
    ("卸载启动器失败（退出代码 {}）。", "Uninstalling the launcher failed (exit code {}).", "ランチャーのアンインストールに失敗しました（終了コード {}）。", "런처를 제거하지 못했습니다(종료 코드 {})."),
    ("无法卸载启动器：", "Could not uninstall the launcher:", "ランチャーをアンインストールできませんでした：", "런처를 제거하지 못했습니다:"),

    // ---- tray icon
    ("hoyoMI Launcher 仍在运行", "hoyoMI Launcher is still running", "hoyoMI Launcher は引き続き実行中です", "hoyoMI Launcher가 아직 실행 중입니다"),
    ("下载会在后台继续。点击托盘图标可重新打开。", "Downloads continue in the background. Click the tray icon to open it again.", "ダウンロードはバックグラウンドで続行されます。タスクトレイのアイコンをクリックすると再び開けます。", "다운로드는 백그라운드에서 계속됩니다. 트레이 아이콘을 클릭하면 다시 열 수 있습니다."),
    ("下载中", "Downloading", "ダウンロード中", "다운로드 중"),
    ("正在准备…", "Preparing…", "準備中…", "준비 중…"),
    ("任务已完成。", "Task finished.", "タスクが完了しました。", "작업이 완료되었습니다."),
    ("任务失败，打开启动器查看原因。", "Task failed. Open the launcher for details.", "タスクに失敗しました。ランチャーを開いて原因を確認してください。", "작업에 실패했습니다. 런처를 열어 원인을 확인하세요."),
    ("显示主窗口", "Open hoyoMI Launcher", "hoyoMI Launcher を開く", "hoyoMI Launcher 열기"),
    ("退出", "Quit", "終了", "종료"),

    ("{1} 已更新到 {2}，可以在启动器里更新了。", "{1} {2} is out: it can be updated in the launcher.", "{1} {2} が公開されました。ランチャーでアップデートできます。", "{1} {2} 버전이 나왔습니다. 런처에서 업데이트할 수 있습니다."),
    ("{1} {2} 的预下载已开放。", "The pre-download of {1} {2} is open.", "{1} {2} の事前ダウンロードが始まりました。", "{1} {2} 사전 다운로드가 열렸습니다."),
    ("hoyoMI Launcher 有新版本 {} 可以更新。", "hoyoMI Launcher {} is available.", "hoyoMI Launcher {} にアップデートできます。", "hoyoMI Launcher {} 버전으로 업데이트할 수 있습니다."),
    // ---- languages a game can be set to
    ("简体中文", "Chinese (Simplified)", "簡体字中国語", "중국어(간체)"),
    ("繁体中文", "Chinese (Traditional)", "繁体字中国語", "중국어(번체)"),
    ("法语", "French", "フランス語", "프랑스어"),
    ("德语", "German", "ドイツ語", "독일어"),
    ("西班牙语", "Spanish", "スペイン語", "스페인어"),
    ("葡萄牙语", "Portuguese", "ポルトガル語", "포르투갈어"),
    ("俄语", "Russian", "ロシア語", "러시아어"),
    ("泰语", "Thai", "タイ語", "태국어"),
    ("越南语", "Vietnamese", "ベトナム語", "베트남어"),
    ("印尼语", "Indonesian", "インドネシア語", "인도네시아어"),
    ("土耳其语", "Turkish", "トルコ語", "튀르키예어"),
    ("意大利语", "Italian", "イタリア語", "이탈리아어"),
    ("文本语言", "Text language", "テキスト言語", "텍스트 언어"),
    ("语音语言", "Voice language", "ボイス言語", "음성 언어"),

    // ---- in-game settings: names and values
    ("宽度", "Width", "幅", "너비"),
    ("高度", "Height", "高さ", "높이"),
    ("帧率", "FPS", "フレームレート", "프레임 레이트"),
    ("战斗帧率", "FPS in combat", "戦闘中のフレームレート", "전투 중 프레임 레이트"),
    ("界面帧率", "FPS in menus", "メニュー画面のフレームレート", "메뉴 화면 프레임 레이트"),
    ("垂直同步", "VSync", "垂直同期", "수직 동기화"),
    ("渲染精度", "Render resolution", "レンダリング精度", "렌더링 정밀도"),
    ("渲染精度", "Render scale", "レンダリング精度", "렌더링 정밀도"),
    ("阴影质量", "Shadow quality", "影の品質", "그림자 품질"),
    ("后期效果", "Visual effects", "ポストエフェクト", "후처리 효과"),
    ("后期效果", "Post FX quality", "ポストエフェクト", "후처리 효과"),
    ("特效质量", "SFX quality", "エフェクトの品質", "특수 효과 품질"),
    ("场景细节", "Environment detail", "シーンの詳細度", "배경 디테일"),
    ("抗锯齿", "Anti-aliasing", "アンチエイリアス", "안티앨리어싱"),
    ("体积雾", "Volumetric fog", "ボリュームフォグ", "볼류메트릭 포그"),
    ("反射", "Reflections", "反射", "반사"),
    ("反射质量", "Reflection quality", "反射の品質", "반사 품질"),
    ("动态模糊", "Motion blur", "モーションブラー", "모션 블러"),
    ("泛光效果", "Bloom", "ブルーム", "블룸"),
    ("人群密度", "Crowd density", "群衆の密度", "군중 밀도"),
    ("次表面散射", "Subsurface scattering", "サブサーフェススキャタリング", "서브서피스 스캐터링"),
    ("多人游戏队友特效", "Co-op teammate effects", "マルチプレイ時のチームメイトのエフェクト", "멀티플레이 시 팀원 특수 효과"),
    ("各向异性采样", "Anisotropic filtering", "異方性フィルタリング", "이방성 필터링"),
    ("全局光照", "Global illumination", "グローバルイルミネーション", "글로벌 일루미네이션"),
    ("角色动态高精度", "Dynamic character resolution", "キャラクターの動的高解像度", "캐릭터 동적 고해상도"),
    ("光照质量", "Light quality", "ライティングの品質", "조명 품질"),
    ("光照质量", "Lighting quality", "ライティングの品質", "조명 품질"),
    ("角色质量", "Character quality", "キャラクターの品質", "캐릭터 품질"),
    ("角色自阴影", "Character self-shadow", "キャラクターのセルフシャドウ", "캐릭터 셀프 섀도"),
    ("天气质量", "Weather quality", "天候の品質", "날씨 품질"),
    ("细节层次", "Level of detail", "詳細度（LOD）", "디테일 수준(LOD)"),
    ("粒子质量", "Particle quality", "パーティクルの品質", "파티클 품질"),
    ("主音量", "Main volume", "マスター音量", "마스터 음량"),
    ("音乐音量", "Music volume", "BGM の音量", "음악 음량"),
    ("音效音量", "SFX volume", "効果音の音量", "효과음 음량"),
    ("语音音量", "Voice volume", "ボイスの音量", "음성 음량"),
    ("关闭", "Off", "オフ", "꺼짐"),
    ("开启", "On", "オン", "켜짐"),
    ("部分屏蔽", "Partially off", "一部オフ", "일부 꺼짐"),
    ("最低", "Lowest", "最低", "최저"),
    ("非常低", "Very low", "非常に低い", "매우 낮음"),
    ("低", "Low", "低", "낮음"),
    ("中", "Medium", "中", "중간"),
    ("高", "High", "高", "높음"),
    ("非常高", "Very high", "非常に高い", "매우 높음"),
    ("非常高", "Extreme", "非常に高い", "매우 높음"),
    ("极高", "Very high", "非常に高い", "매우 높음"),
    ("极高", "Ultra", "ウルトラ", "울트라"),
    ("最高", "Highest", "最高", "최고"),
];

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    fn has_han(s: &str) -> bool {
        s.chars().any(|c| ('\u{4e00}'..='\u{9fff}').contains(&c))
    }

    /// The string literals of a Rust source file, each with whether only a
    /// comma (and white space) separates it from the literal before it.
    fn literals(source: &str) -> Vec<(String, bool)> {
        let chars: Vec<char> = source.chars().collect();
        let mut out = Vec::new();
        let mut i = 0;
        // What stands between the previous literal and here.
        let mut gap = String::from("x");
        while i < chars.len() {
            let c = chars[i];
            if c == '/' && chars.get(i + 1) == Some(&'/') {
                while i < chars.len() && chars[i] != '\n' {
                    i += 1;
                }
            } else if c == '\'' && chars.get(i + 2) == Some(&'\'') {
                // A character, such as '"'.
                gap.push('x');
                i += 3;
            } else if c == '\'' && chars.get(i + 1) == Some(&'\\') && chars.get(i + 3) == Some(&'\'') {
                gap.push('x');
                i += 4;
            } else if c == '"' {
                let mut text = String::new();
                i += 1;
                while i < chars.len() && chars[i] != '"' {
                    if chars[i] == '\\' {
                        i += 1;
                        match chars[i] {
                            'n' => text.push('\n'),
                            't' => text.push('\t'),
                            '\n' => {
                                // A line continuation swallows the indentation after it.
                                while chars.get(i + 1).is_some_and(|c| c.is_whitespace()) {
                                    i += 1;
                                }
                            }
                            other => text.push(other),
                        }
                    } else {
                        text.push(chars[i]);
                    }
                    i += 1;
                }
                i += 1;
                out.push((text, gap.trim() == ","));
                gap.clear();
            } else {
                gap.push(c);
                i += 1;
            }
        }
        out
    }

    /// Every (Chinese, English) pair written next to each other in the sources.
    fn pairs_in_sources() -> HashSet<(String, String)> {
        // The folder and the folders in it: the pages of the interface are
        // in one of their own.
        let mut dirs = vec![std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src")];
        let mut files = Vec::new();
        while let Some(dir) = dirs.pop() {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    dirs.push(path);
                } else if path.extension().is_some_and(|e| e == "rs") && path.file_name().is_some_and(|n| n != "i18n.rs") {
                    files.push(path);
                }
            }
        }
        assert!(files.len() > 30, "the sources were not found");
        let mut pairs = HashSet::new();
        for path in files {
            let lits = literals(&std::fs::read_to_string(&path).unwrap());
            for pair in lits.windows(2) {
                let ((zh, _), (en, follows)) = (&pair[0], &pair[1]);
                if *follows && has_han(zh) && !has_han(en) {
                    pairs.insert((zh.clone(), en.clone()));
                }
            }
        }
        pairs
    }

    #[test]
    fn every_text_is_translated() {
        let missing: Vec<_> = pairs_in_sources().into_iter().filter(|(zh, en)| find(zh, en).is_none()).collect();
        assert!(missing.is_empty(), "no Japanese / Korean for: {:#?}", missing);
    }

    #[test]
    fn no_stale_rows() {
        let used = pairs_in_sources();
        let stale: Vec<_> = TABLE.iter().filter(|r| !used.contains(&(r.0.to_string(), r.1.to_string()))).collect();
        assert!(stale.is_empty(), "rows nothing uses any more: {:#?}", stale);
    }

    #[test]
    fn two_values_go_where_their_numbers_are() {
        let filled = |lang| {
            tr2(
                lang,
                "磁盘空间不足：需要 {1}，目前可用 {2}。请清理这个磁盘，或换一个空间更大的磁盘，然后重试。",
                "Not enough disk space: {1} needed, {2} free. Free up space on this drive, or use a drive with more room, then retry.",
                "5 GB",
                "{1} GB",
            )
        };
        // A value that itself reads like a placeholder is left as it is.
        assert!(filled(Lang::En).starts_with("Not enough disk space: 5 GB needed, {1} GB free. Free up"), "{}", filled(Lang::En));
        assert!(filled(Lang::Zh).starts_with("磁盘空间不足：需要 5 GB，目前可用 {1} GB。请清理"), "{}", filled(Lang::Zh));
        assert!(filled(Lang::Ja).contains("必要な容量は 5 GB、現在の空き容量は {1} GB です"), "{}", filled(Lang::Ja));
        assert!(filled(Lang::Ko).contains("필요한 공간은 5 GB, 현재 사용 가능한 공간은 {1} GB입니다"), "{}", filled(Lang::Ko));
    }

    #[test]
    fn rows_are_complete_and_unique() {
        let mut seen = HashSet::new();
        for r in TABLE {
            assert!(seen.insert((r.0, r.1)), "listed twice: {:?}", r);
            assert!(!r.2.trim().is_empty() && !r.3.trim().is_empty(), "empty translation: {:?}", r);
            // A placeholder must survive translation, once.
            let holes = |s: &str| s.matches("{}").count();
            assert!(holes(r.0) <= 1, "more than one placeholder: {:?}", r);
            assert!([r.1, r.2, r.3].iter().all(|s| holes(s) == holes(r.0)), "placeholders differ: {:?}", r);
            // Numbered ones (see `tr2`): both or neither, once each, and
            // not mixed with the plain one.
            let numbered = |s: &str| (s.matches("{1}").count(), s.matches("{2}").count());
            assert!(matches!(numbered(r.0), (0, 0) | (1, 1)), "numbered placeholders: {:?}", r);
            assert!(numbered(r.0) == (0, 0) || holes(r.0) == 0, "two kinds of placeholder: {:?}", r);
            assert!([r.1, r.2, r.3].iter().all(|s| numbered(s) == numbered(r.0)), "numbered placeholders differ: {:?}", r);
            // Japanese has kana or kanji; Korean has hangul, unless the
            // text is a name that stays as it is.
            let hangul = r.3.chars().any(|c| ('\u{ac00}'..='\u{d7a3}').contains(&c));
            assert!(hangul || !has_han(r.3), "Korean column holds Chinese: {:?}", r);
            let kana = r.2.chars().any(|c| ('\u{3040}'..='\u{30ff}').contains(&c));
            assert!(kana || has_han(r.2), "Japanese column has no Japanese: {:?}", r);
        }
    }
}
