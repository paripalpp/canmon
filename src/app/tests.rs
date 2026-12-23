use super::*;
use std::sync::mpsc::channel;

fn app() -> App {
    let (_tx, rx) = channel();
    let mut a = App::new("t".into(), Bus::Demo, rx, Instant::now());
    a.protos = crate::proto::load_all(&[]).0;
    a
}

fn feedback(motor: u8) -> Frame {
    Frame::new((2 << 24) | ((motor as u32) << 8) | 0xFD, true, vec![0x7F, 0xFF, 0x7F, 0xFF, 0x7F, 0xFF, 0x01, 0x2C])
}

#[test]
fn model_variants_do_not_duplicate_a_device() {
    let mut a = app();
    a.set_protocol("robstride:rs03"); // 選択中は rs03
    a.add_device("robstride:rs02:8"); // ID 8 は rs02 として登録
    for _ in 0..3 {
        a.track_device(&feedback(8));
    }
    assert_eq!(a.devices.len(), 1, "{:?}", a.devices.keys().collect::<Vec<_>>());
    let d = a.devices.values().next().unwrap();
    assert_eq!(a.protos[d.proto].name, "robstride:rs02");
    assert_eq!(d.rx, 3);
    // 別のIDは選択中のモデルで自動検出される
    a.track_device(&feedback(9));
    assert_eq!(a.devices.len(), 2);
    // 同じIDを別機種で手動追加しても増えない
    a.add_device("robstride:rs03:8");
    assert_eq!(a.devices.len(), 2);
    // 別ファミリーなら同じアドレスで共存できる
    a.add_device("odrive:8");
    assert_eq!(a.devices.len(), 3);
}

#[test]
fn changing_device_protocol_keeps_single_entry() {
    let mut a = app();
    a.set_protocol("robstride:rs03");
    a.track_device(&feedback(8));
    assert_eq!(a.devices.len(), 1);
    a.set_device_protocol("robstride:rs02");
    for _ in 0..2 {
        a.track_device(&feedback(8));
    }
    assert_eq!(a.devices.len(), 1);
    assert_eq!(a.protos[a.devices.values().next().unwrap().proto].name, "robstride:rs02");
}

#[test]
fn model_info_switches_device_to_the_reported_model() {
    let mut a = app();
    a.set_protocol("robstride:rs03"); // 選択中は rs03 だが、実機は RS02
    let info = |model: u8| Frame::new(0x020008FD, true, vec![0x00, 0xC4, 0x56, 0x00, model, 0x03, 0x14, 0x07]);
    a.track_device(&feedback(8)); // まず rs03 として検出される
    assert_eq!(a.protos[a.devices.values().next().unwrap().proto].name, "robstride:rs03");
    a.track_device(&info(2));
    assert_eq!(a.devices.len(), 1);
    let d = a.devices.values().next().unwrap();
    assert_eq!(a.protos[d.proto].name, "robstride:rs02");
    assert!(d.msgs.iter().all(|m| m.name == "ModelInfo"), "{:?}", d.msgs.iter().map(|m| &m.name).collect::<Vec<_>>());
    assert!(a.status.contains("robstride:rs02"));
    // 切り替え後の同じ ModelInfo や Feedback で重複しない
    a.track_device(&info(2));
    a.track_device(&feedback(8));
    assert_eq!(a.devices.len(), 1);
    // 登録外の ID でも ModelInfo から検出して、その機種で登録される
    let mut b = app();
    b.set_protocol("robstride:rs00");
    b.track_device(&Frame::new(0x020009FD, true, vec![0x00, 0xC4, 0x56, 0x00, 0x03, 0x01, 0x32, 0x07]));
    assert_eq!(b.devices.len(), 1);
    assert_eq!(b.protos[b.devices.values().next().unwrap().proto].name, "robstride:rs03");
}

#[test]
fn dangerous_actions_need_a_second_enter() {
    let mut a = app();
    a.add_device("robstride:rs03:8");
    let pi = a.devices.keys().next().unwrap().0;
    a.act_sel = a.protos[pi].actions.iter().position(|x| x.name.contains("Encoder_Calib")).unwrap();
    a.action_start();
    assert_eq!(a.trace.len(), 0, "1回目は送らない");
    assert!(a.status.contains("もう一度 Enter"), "{}", a.status);
    a.action_start();
    assert_eq!(a.trace.len(), 1, "2回目で送る");
    assert_eq!(a.trace.back().unwrap().id, 0x0500FD08);
    // 確認が不要なアクションは1回で送る
    a.act_sel = a.protos[pi].actions.iter().position(|x| x.kind == "ping").unwrap();
    let n = a.trace.len();
    a.action_start();
    assert_eq!(a.trace.len(), n + 1);
}
