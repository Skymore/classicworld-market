//! Desktop preferences. Keep the HUD palette and recorded data independent.
use std::cell::Cell;
use windows_sys::Win32::{Globalization::GetUserDefaultUILanguage, System::Registry::*};
thread_local! {
    static DARK:Cell<bool>=const{Cell::new(false)};
    static LANG:Cell<u16>=const{Cell::new(4)};
}
pub fn refresh() {
    let s = crate::settings::current();
    LANG.set(match s.language.as_str() {
        "en" => 9,
        "ko" => 18,
        "system" => unsafe { GetUserDefaultUILanguage() & 0x3ff },
        _ => 4,
    });
    DARK.set(match s.theme.as_str() {
        "dark" => true,
        "system" => system_dark(),
        _ => false,
    })
}
fn system_dark() -> bool {
    let mut light = 1u32;
    let mut size = 4;
    // SAFETY: DWORD output is writable and both strings are NUL-terminated.
    unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            crate::wide(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize").as_ptr(),
            crate::wide("AppsUseLightTheme").as_ptr(),
            RRF_RT_REG_DWORD,
            std::ptr::null_mut(),
            std::ptr::addr_of_mut!(light).cast(),
            &mut size,
        ) == 0
            && light == 0
    }
}
pub fn dark() -> bool {
    DARK.get()
}
pub fn tr(s: &str) -> &str {
    let lang = LANG.get();
    if lang == 4 || s.len() > 640 {
        return s;
    }
    let (en,ko)=match s{
        "实时采集"=>("Live capture","실시간 수집"),
        "录像与历史"=>("Replay & history","기록 보기"),
        "画面识别"=>("Screen scan","화면 인식"),
        "导入截图"=>("Open PNG","스크린샷 열기"),
        "上传市场记录"=>("Upload shops","상점 업로드"),
        "检查更新"=>("Check updates","업데이트 확인"),
        "停止"=>("Stop","중지"),
        "上传刷图与名单"=>("Upload stats","통계 업로드"),
        "本房跑店"=>("Scan room","현재 방 스캔"),
        "跑店并换线"=>("Scan & switch","스캔 후 채널 변경"),
        "跨房扫描"=>("Tour rooms","여러 방 스캔"),
        "查询物价"=>("Prices","시세 조회"),
        "采集身份"=>("Collector ID","수집 ID"),
        "回环兼容"=>("Loopback","루프백"),
        "修复历史"=>("Repair","기록 복구"),
        "设置与估价"=>("Settings","설정 및 가격"),
        "导入旧设置"=>("Import","설정 가져오기"),
        "保存设置"=>("Save","저장"),
        "取消"=>("Cancel","취소"),
        "悬浮窗"=>("HUD","HUD"),
        "暂停 / 继续"=>("Pause","일시 중지"),
        "结束本场"=>("End run","기록 종료"),
        "采集工作台"=>("Dashboard","수집 대시보드"),
        "本地测试版    ·    独立目录    ·    自动上传关闭"=>("Local preview   /   Manual uploads","로컬 테스트   /   수동 업로드"),
        "已结束"=>("Stopped","종료"),
        "运行中"=>("Running","실행 중"),
        "已取消"=>("Cancelled","취소됨"),
        "已保存到测试版"=>("Saved to preview","테스트 버전에 저장됨"),
        "已预览，保存后才应用到测试版。"=>("Preview only. Save to apply.","저장하면 적용됩니다."),
        "请先结束当前任务。"=>("Stop the current task first.","먼저 작업을 중지하세요."),
        "选择左侧功能开始。采集、上传与跑店需单独启动。"=>("Choose an action on the left. Capture, uploads and scans start separately.","왼쪽에서 작업을 선택하세요. 수집, 업로드 및 스캔은 따로 시작합니다."),
        "编辑 JSON 或导入刷图、桌面设置"=>("Edit JSON or import legacy settings","JSON 편집 또는 이전 설정 가져오기"),
        "OneBanana    /    Rust 测试版 0.8.37"=>("OneBanana    /    Rust Preview 0.8.37","OneBanana    /    Rust 테스트 0.8.37"),
        _ if s.starts_with("实时采集需要管理员权限。打开采集后")=>("Live capture needs administrator rights and a fresh game connection.\r\n\r\nOpen JSONL, gzip or local JSON summaries. Screen scans queue stable shops. PNG import is preview only.\r\n\r\nUploads require confirmation. Automated scans are off by default. Ctrl+Alt+F11 stops scans. Settings include prices, alerts and hotkeys.\r\n\r\nDetailed results and confirmations are in Chinese.","실시간 수집에는 관리자 권한과 새 게임 연결이 필요합니다.\r\n\r\nJSONL, gzip 및 JSON 요약을 열 수 있습니다. PNG는 미리보기만 제공합니다.\r\n\r\n업로드에는 확인이 필요합니다. 자동 스캔은 기본적으로 꺼져 있습니다. Ctrl+Alt+F11로 중지합니다. 설정에서 가격, 알림, 단축키를 변경하세요.\r\n\r\n상세 결과와 확인 메시지는 중국어입니다."),
        _=>return s,
    };
    if lang == 18 {
        ko
    } else {
        en
    }
}
#[test]
fn menus_and_raw_data() {
    LANG.set(18);
    assert_eq!(tr("导入旧设置"), "설정 가져오기");
    LANG.set(9);
    assert_eq!(tr("上传市场记录"), "Upload shops");
    assert_eq!(tr(r#"{"title":"停止"}"#), r#"{"title":"停止"}"#);
    LANG.set(4);
    assert_eq!(tr("设置与估价"), "设置与估价");
}
