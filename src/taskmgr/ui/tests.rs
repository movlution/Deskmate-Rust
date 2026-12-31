//! Synthetic Task Manager samples, navigation, rendering and input checks.

use super::*;
use crate::taskmgr::calc::{ProcEntry, ProcessCategory, build_process_groups};
use crate::taskmgr::services::ServiceStartType;
use crate::taskmgr::startup::StartupSource;
use crate::taskmgr::sys::{CpuSpec, GpuSpec, HardwareSpecs, MemoryDetails};
use crate::taskmgr::users::{SessionState, UserRow};
use crate::ui::painter::shot;

fn synthetic_sample() -> Arc<FullSample> {
    let p1 = ProcEntry {
        id: ProcId { pid: 1001, create_time: 10 },
        image: "browser.exe".into(),
        display: "Synthetic Browser".into(),
        company: Some("Example Corp".into()),
        user: Some("Alice".into()),
        arch: Some("x64"),
        priority: Some(PriorityClass::Normal),
        session_id: 1,
        cpu: 18.4,
        cpu_time_100ns: 120_000_000,
        mem: 920 * 1024 * 1024,
        disk_bps: 4 * 1024 * 1024,
        gpu: 12.0,
        threads: 42,
        handles: 1280,
        status: ProcessStatus::Running,
        has_window: true,
        ..Default::default()
    };
    let p2 = ProcEntry {
        id: ProcId { pid: 1002, create_time: 11 },
        image: "editor.exe".into(),
        display: "Code Editor".into(),
        company: Some("Example Dev".into()),
        user: Some("Alice".into()),
        arch: Some("x64"),
        priority: Some(PriorityClass::AboveNormal),
        session_id: 1,
        cpu: 4.2,
        cpu_time_100ns: 45_000_000,
        mem: 640 * 1024 * 1024,
        status: ProcessStatus::Efficiency,
        has_window: true,
        ..Default::default()
    };
    let details = vec![p1.clone(), p2.clone()];
    let groups = build_process_groups(details.clone());
    Arc::new(FullSample {
        cpu: 22.6,
        cpu_kernel: 6.2,
        per_core: vec![24.0, 18.0, 42.0, 12.0, 19.0, 30.0, 8.0, 22.0],
        cpu_mhz: 3650,
        uptime_ms: 93_661_000,
        mem: MemoryDetails {
            used_phys: 9 * 1024 * 1024 * 1024,
            avail_phys: 7 * 1024 * 1024 * 1024,
            total_phys: 16 * 1024 * 1024 * 1024,
            commit_total: 12 * 1024 * 1024 * 1024,
            commit_limit: 24 * 1024 * 1024 * 1024,
            commit_peak: 14 * 1024 * 1024 * 1024,
            cached: 3 * 1024 * 1024 * 1024,
            paged_pool: 480 * 1024 * 1024,
            nonpaged_pool: 290 * 1024 * 1024,
            processes: 142,
            threads: 2150,
            handles: 64200,
        },
        disks: vec![crate::taskmgr::sampler::DiskSample { name: "0 C:".into(), active_pct: 18.0, read_bps: 12 * 1024 * 1024, write_bps: 5 * 1024 * 1024, avg_response_ms: 0.9 }],
        nets: vec![crate::taskmgr::sampler::NetSample { luid: 1, name: "Wi-Fi".into(), description: "Synthetic Wi-Fi 6".into(), is_wifi: true, recv_bps: 2_500_000, send_bps: 420_000, link_speed_bps: 1_200_000_000, ipv4: "192.0.2.10".into(), ipv6: "::1".into() }],
        gpus: vec![crate::taskmgr::sampler::GpuSample { luid: (0, 1), name: "Synthetic GPU".into(), dedicated_used: 2 * 1024 * 1024 * 1024, dedicated_total: 8 * 1024 * 1024 * 1024, shared_used: 512 * 1024 * 1024, shared_total: 8 * 1024 * 1024 * 1024, temp_c: Some(52), ..Default::default() }],
        disk_total_bps: 17 * 1024 * 1024,
        net_total_bps: 2_920_000,
        gpu_total_pct: 14.0,
        specs: HardwareSpecs {
            cpu: CpuSpec { name: "Synthetic 8-Core CPU".into(), logical_cores: 8, physical_cores: 4, sockets: 1, base_mhz: 3200, l1_bytes: 256 * 1024, l2_bytes: 4 * 1024 * 1024, l3_bytes: 16 * 1024 * 1024, virtualization: true },
            gpus: vec![GpuSpec { luid: (0, 1), name: "Synthetic GPU".into(), vendor_id: 0x10DE, dedicated_total: 8 * 1024 * 1024 * 1024, shared_total: 8 * 1024 * 1024 * 1024 }],
            npu_luids: Vec::new(),
        },
        users: vec![UserRow { session_id: 1, user: "Alice".into(), state: SessionState::Active, cpu: 22.6, mem: 1560 * 1024 * 1024, disk_bps: 4 * 1024 * 1024, gpu: 12.0, proc_count: 2, groups: groups.clone() }],
        history: vec![crate::taskmgr::history::AppHistoryEntry { key: "browser".into(), display: "Synthetic Browser".into(), exe_path: None, cpu_time_100ns: 120_000_000, peak_mem: 920 * 1024 * 1024, disk_io_bytes: 90 * 1024 * 1024, gpu_active_ms: 14_000, running: true }],
        groups,
        details,
        ..Default::default()
    })
}

#[test]
fn all_seven_pages_render_cleanly_at_standard_and_min_sizes() {
    let cfg = Config::default();
    let sample = synthetic_sample();
    for theme_name in ["balatro", "light"] {
        let theme = &cfg.themes[theme_name];
        for (w, h) in [(1080u32, 700u32), (760u32, 480u32)] {
            let mut ui = FullTaskMgr::new();
            ui.take_sample(&sample);
            ui.startup_items.push(StartupItem {
                id: "s1".into(),
                name: "Sample Tool".into(),
                publisher: "Example".into(),
                command: "sample.exe".into(),
                exe_path: None,
                source: StartupSource::HkcuRun,
                enabled: true,
                disabled_by_policy: false,
                reg_key: String::new(),
                reg_name: "Sample".into(),
                approval_key: String::new(),
            });
            ui.service_items.push(ServiceItem {
                name: "Spooler".into(),
                display_name: "Print Spooler".into(),
                pid: 888,
                status: ServiceStatus::Running,
                start_type: ServiceStartType::Automatic,
            });
            for page in FullPage::ALL {
                ui.page = page;
                let name = format!("taskmgr-full-{theme_name}-{w}-{page:?}");
                let px = shot::themed_at(&name, w, h, 1.0, theme, |p| {
                    ui.draw(p, RectF { x: 0.0, y: 0.0, w: w as f32, h: h as f32 });
                });
                assert!(px.chunks_exact(4).any(|c| c != &px[..4]), "empty render for {name}");
                assert!(!ui.hits.is_empty(), "missing hit regions for {name}");
            }
        }
    }
}

#[test]
fn process_category_badge_check() {
    assert_eq!(ProcessCategory::App.label_key(), "Apps");
}

#[test]
fn modal_click_inside_preserves_modal_and_backdrop_closes_it() {
    let cfg = Config::default();
    let theme = &cfg.themes["balatro"];
    let mut ui = FullTaskMgr::new();
    ui.take_sample(&synthetic_sample());
    ui.open_run_modal();
    let _ = shot::themed_at("taskmgr-modal-click", 1080, 700, 1.0, theme, |p| {
        ui.draw(p, RectF { x: 0.0, y: 0.0, w: 1080.0, h: 700.0 });
    });
    // Clicking the input box preserves the modal and reports text cursor.
    let input_r = ui.hits.iter().find(|(_, h)| matches!(h, FullHit::ModalInput)).expect("modal input hit").0;
    let _ = ui.on_move(input_r.x + 10.0, input_r.y + 10.0);
    assert_eq!(ui.cursor_target(), crate::window::cursor::Target::Text);
    assert!(!ui.on_click(input_r.x + 10.0, input_r.y + 10.0, false, false));
    assert!(ui.modal.is_some());
    // Clicking empty interior inside modal box preserves it.
    let box_r = ui.hits.iter().find(|(_, h)| matches!(h, FullHit::Noop)).expect("modal noop hit").0;
    assert!(!ui.on_click(box_r.x + 4.0, box_r.y + 4.0, false, false));
    assert!(ui.modal.is_some());
    // Clicking outside closes the modal.
    assert!(ui.on_click(10.0, 10.0, false, false));
    assert!(ui.modal.is_none());
    assert!(!ui.on_leave());
}

#[test]
fn ctrl_hold_freezes_process_list_while_updating_metrics() {
    let mut ui = FullTaskMgr::new();
    let first = synthetic_sample();
    ui.take_sample(&first);
    assert!(Arc::ptr_eq(ui.sample.as_ref().unwrap(), &first));
    assert_eq!(first.groups.len(), 2);
    assert!(ui.set_ctrl_held(true));
    let mut second = (*first).clone();
    second.cpu = 77.5;
    second.groups.pop();
    second.details.pop();
    let second = Arc::new(second);
    ui.take_sample(&second);
    let cur = ui.sample.as_ref().unwrap();
    assert_eq!(cur.groups.len(), 2);
    assert!((cur.cpu - 77.5).abs() < 0.01);
    assert_eq!(first.details.len(), 2);
    assert_eq!(cur.details.len(), 2);
    assert_ne!(first.cpu, cur.cpu);
    assert!(ui.set_ctrl_held(false));
    ui.take_sample(&second);
    assert!(Arc::ptr_eq(ui.sample.as_ref().unwrap(), &second));
    assert_eq!(second.details.len(), 1);
}

#[test]
fn context_menu_supports_efficiency_toggle_go_to_details_and_all_six_priorities() {
    let mut ui = FullTaskMgr::new();
    let sample = synthetic_sample();
    ui.take_sample(&sample);
    // Select editor (Efficiency mode).
    let editor_key = sample.groups.iter().find(|g| g.display == "Code Editor").unwrap().key.clone();
    ui.selected_row = Some(editor_key);
    ui.open_context_menu(200.0, 200.0);
    let items = &ui.menu.as_ref().unwrap().items;
    assert!(items.iter().any(|it| matches!(it.choice, MenuChoice::GoToDetails(1002))));
    assert!(items.iter().any(|it| matches!(it.choice, MenuChoice::Efficiency(false))));
    assert!(items.iter().any(|it| matches!(it.choice, MenuChoice::OpenPriorityMenu)));
    assert!(ui.handle_hit(FullHit::MenuAction(MenuChoice::OpenPriorityMenu)));
    let pr_items = &ui.menu.as_ref().unwrap().items;
    let pr_count = pr_items.iter().filter(|it| matches!(it.choice, MenuChoice::Priority(_))).count();
    assert_eq!(pr_count, 6);
    assert!(pr_items.iter().any(|it| it.label.starts_with("✓ ") && matches!(it.choice, MenuChoice::Priority(PriorityClass::AboveNormal))));
    assert!(ui.handle_hit(FullHit::MenuAction(MenuChoice::BackToMainMenu)));
    assert!(ui.menu.as_ref().unwrap().items.iter().any(|it| matches!(it.choice, MenuChoice::OpenPriorityMenu)));
}

#[test]
fn search_filter_and_always_on_top_accessors() {
    let mut cfg = Config::default();
    cfg.taskmgr.always_on_top = true;
    let mut ui = FullTaskMgr::new();
    ui.apply_config(&cfg);
    assert!(ui.always_on_top());
    assert!(ui.on_key(VIRTUAL_KEY(b'F' as u16), true, false));
    assert!(ui.search_focused);
    assert!(ui.on_char('b'));
    assert_eq!(ui.search.text, "b");
    assert!(ui.on_key(VK_ESCAPE, false, false));
    assert!(ui.search.text.is_empty());
}
