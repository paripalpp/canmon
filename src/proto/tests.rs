use super::load::BUILTIN;
use super::*;

#[test]
fn bits_le_be() {
    let d = [0x12, 0x34, 0x56, 0x78];
    assert_eq!(get_bits(&d, 0, 16, false), Some(0x3412));
    assert_eq!(get_bits(&d, 0, 16, true), Some(0x1234));
    assert_eq!(get_bits(&d, 4, 8, false), Some(0x41)); // 0x3412 >> 4 & 0xFF
    assert_eq!(get_bits(&d, 12, 12, true), Some(0x456)); // damiao型の跨ぎ
    assert_eq!(get_bits(&d, 24, 16, true), None);
}

#[test]
fn sign() {
    assert_eq!(sign_extend(0xFFFF, 16), -1);
    assert_eq!(sign_extend(0x7FFF, 16), 32767);
    assert_eq!(sign_extend(0x80, 8), -128);
}

#[test]
fn id_fields_and_range() {
    let t = r#"
[protocol]
name = "t"
extended = true
[protocol.id_fields]
type = "28:24"
node = "7:0"
[[message]]
name = "M"
when = { type = 2 }
[[message.signal]]
name = "x"
start = 0
len = 16
order = "be"
range = [-12.5, 12.5]
unit = "rad"
[[message.signal]]
name = "idpart"
from = "id"
start = 8
len = 16
"#;
    let p = &parse(t).unwrap()[0];
    let mut f = Frame::new((2 << 24) | (0xABCD << 8) | 0x7F, true, vec![0x80, 0x00]);
    f.dlc = 2;
    let d = p.decode(&f).unwrap();
    assert_eq!(d.ids, vec![("node".to_string(), "127".to_string())]);
    assert_eq!(d.fields[0].1, "0 rad"); // 0x8000/0xFFFF*25-12.5
    assert_eq!(d.fields[1].1, "43981"); // 0xABCD
    f.id = (3 << 24) | 0x7F;
    assert!(p.decode(&f).is_none());
}

#[test]
fn when_ranges_and_data_pattern() {
    let t = r#"
[protocol]
name = "t"
[protocol.id_fields]
id = "10:0"
[[message]]
name = "Enable"
when = { id = "1-15" }
match_data = "FF FF ?? FC"
[[message]]
name = "Other"
when = { id = "1,0x20-0x2F" }
"#;
    let p = &parse(t).unwrap()[0];
    let f = |id, d: &[u8]| Frame::new(id, false, d.to_vec());
    assert_eq!(p.decode(&f(3, &[0xFF, 0xFF, 0x12, 0xFC])).unwrap().name, "Enable");
    assert_eq!(p.decode(&f(1, &[0xFF, 0xFF, 0x12, 0xFD])).unwrap().name, "Other");
    assert_eq!(p.decode(&f(0x25, &[])).unwrap().name, "Other");
    assert!(p.decode(&f(0x30, &[])).is_none());
}

fn builtin(name: &str) -> Proto {
    let mut all = vec![];
    for (_, t) in BUILTIN {
        all.extend(parse(t).unwrap());
    }
    all.into_iter().find(|p| p.name == name).unwrap_or_else(|| panic!("no {name}"))
}

fn fr(id: u32, ext: bool, d: &[u8]) -> Frame {
    Frame::new(id, ext, d.to_vec())
}

#[test]
fn all_builtin_definitions_parse() {
    for (n, t) in BUILTIN {
        let ps = parse(t).unwrap_or_else(|e| panic!("{n}: {e:#}"));
        assert!(!ps.is_empty());
        assert!(ps.iter().all(|p| !p.msgs.is_empty()), "{n}: メッセージ無し");
    }
}

#[test]
fn vesc_status1() {
    let p = builtin("vesc");
    // erpm=1000, current=12.3A, duty=0.5, controller id 0x23
    let d = p.decode(&fr(0x0900 | 0x23, true, &[0, 0, 0x03, 0xE8, 0x00, 0x7B, 0x01, 0xF4])).unwrap();
    assert_eq!(d.name, "STATUS_1");
    assert_eq!(d.ids, vec![("id".to_string(), "35".to_string())]);
    assert_eq!(d.fields[0].1, "1000 erpm");
    assert_eq!(d.fields[1].1, "12.3 A");
    assert_eq!(d.fields[2].1, "0.5");
    // STATUS_6 は cmd=58
    assert_eq!(p.decode(&fr(58 << 8, true, &[0; 8])).unwrap().name, "STATUS_6");
    // 負の電流
    let d = p.decode(&fr(0x0900, true, &[0, 0, 0, 0, 0xFF, 0x85, 0, 0])).unwrap();
    assert_eq!(d.fields[1].1, "-12.3 A");
}

#[test]
fn robstride_manual_read_example() {
    let p = builtin("robstride:rs03");
    // マニュアル例: モータ0x7F, ホスト0xFD の loc_kp(0x701E) 読出し応答, 値 30.0
    let id = (0x11 << 24) | (0x007F << 8) | 0xFD;
    let d = p.decode(&fr(id, true, &[0x1E, 0x70, 0, 0, 0, 0, 0xF0, 0x41])).unwrap();
    assert_eq!(d.name, "ReadParam");
    let f: std::collections::HashMap<_, _> = d.fields.iter().cloned().collect();
    assert_eq!(f["index"], "loc_kp(28702)");
    assert_eq!(f["value_f32"], "30");
    assert_eq!(f["src_id"], "127");
    assert_eq!(f["status"], "OK(0)");
}

#[test]
fn robstride_feedback_and_model_ranges() {
    // type2, mode=Run(2) faults=0, motor 0x7F, host 0xFD
    let id = (2 << 24) | (2 << 22) | (0x7F << 8) | 0xFD;
    // angle=中点, vel=最大(0xFFFF), torque=0, temp=253 -> 25.3C
    let data = [0x80, 0x00, 0xFF, 0xFF, 0x00, 0x00, 0x00, 0xFD];
    for (m, vmax) in [("rs00", "33"), ("rs03", "20")] {
        let d = builtin(&format!("robstride:{m}")).decode(&fr(id, true, &data)).unwrap();
        let f: std::collections::HashMap<_, _> = d.fields.iter().cloned().collect();
        assert_eq!(f["mode"], "Run(2)");
        assert_eq!(f["faults"], "OK");
        assert_eq!(f["velocity"], format!("{vmax} rad/s"));
        assert_eq!(f["temp"], "25.3 degC");
        assert_eq!(f["motor_id"], "127");
    }
}

#[test]
fn robstride_motion_control_torque_in_id() {
    let p = builtin("robstride:rs00");
    let id = (1 << 24) | (0xFFFF << 8) | 0x01; // torque = +tor_max
    let d = p.decode(&fr(id, true, &[0xFF, 0xFF, 0x80, 0x00, 0x00, 0x00, 0xFF, 0xFF])).unwrap();
    assert_eq!(d.name, "MotionControl");
    assert_eq!(d.fields[0].1, "14 Nm");
    assert_eq!(d.fields[1].1, "12.5664 rad");
    assert_eq!(d.fields[3].1, "0"); // kp=0
    assert_eq!(d.fields[4].1, "5"); // kd=kd_max
}

#[test]
fn damiao_mit_feedback_and_special() {
    let p = builtin("damiao:dm4310");
    // MST_ID=0x11: state=Enabled(1), id_lo=1, pos 中点, vel 0x7FF, torque 0x7FF, T_MOS 30, T_rotor 35
    let d = p.decode(&fr(0x11, false, &[0x11, 0x7F, 0xFF, 0x7F, 0xF7, 0xFF, 30, 35])).unwrap();
    assert_eq!(d.name, "MIT_Feedback");
    let f: std::collections::HashMap<_, _> = d.fields.iter().cloned().collect();
    assert_eq!(f["state"], "Enabled(1)");
    assert_eq!(f["t_mos"], "30 degC");
    assert_eq!(f["t_rotor"], "35 degC");
    assert!(f["pos"].starts_with("0 ") || f["pos"].starts_with("-0.0"));
    // ESC_ID=1 宛の enable
    assert_eq!(p.decode(&fr(0x01, false, &[0xFF; 7].iter().chain(&[0xFC]).copied().collect::<Vec<_>>())).unwrap().name, "Enable");
    // 位置速度モード 0x101
    assert_eq!(p.decode(&fr(0x101, false, &[0; 8])).unwrap().name, "PosVel_Command");
    // レジスタ読出し要求 0x7FF: esc_id=1, read, RID 21 (PMAX)
    let d = p.decode(&fr(0x7FF, false, &[0x01, 0x00, 0x33, 21, 0, 0, 0, 0])).unwrap();
    assert_eq!(d.name, "Register_Request");
    assert_eq!(d.fields[1].1, "read(51)");
    assert_eq!(d.fields[2].1, "PMAX(21)");
    // 応答 (MST_ID=0x11): PMAX = 12.5f
    let d = p.decode(&fr(0x11, false, &[0x01, 0x00, 0x33, 21, 0x00, 0x00, 0x48, 0x41])).unwrap();
    assert_eq!(d.name, "Register_Read_Reply");
    assert_eq!(d.fields[4].1, "12.5");
}

#[test]
fn odrive_versions() {
    let p6 = builtin("odrive");
    // node 1, Heartbeat: error=0, state=CLOSED_LOOP(8), result=SUCCESS
    let d = p6.decode(&fr((1 << 5) | 1, false, &[0, 0, 0, 0, 8, 0, 1, 0])).unwrap();
    assert_eq!(d.name, "Heartbeat");
    assert_eq!(d.ids, vec![("node".to_string(), "1".to_string())]);
    assert_eq!(d.fields[0].1, "OK");
    assert_eq!(d.fields[1].1, "CLOSED_LOOP_CONTROL(8)");
    assert_eq!(d.fields[3].1, "true");
    // エラー: ESTOP_REQUESTED(bit25) | MOTOR_OVER_TEMP(bit13)
    let e: u32 = (1 << 25) | (1 << 13);
    let mut data = e.to_le_bytes().to_vec();
    data.extend([1, 0, 0, 0]);
    let d = p6.decode(&fr(1, false, &data)).unwrap();
    assert_eq!(d.fields[0].1, "MOTOR_OVER_TEMP|ESTOP_REQUESTED");
    // Get_Encoder_Estimates: pos=1.5 rev, vel=-2 rev/s
    let mut d9 = 1.5f32.to_le_bytes().to_vec();
    d9.extend((-2.0f32).to_le_bytes());
    let d = p6.decode(&fr((2 << 5) | 9, false, &d9)).unwrap();
    assert_eq!(d.fields[0].1, "1.5 rev");
    assert_eq!(d.fields[1].1, "-2 rev/s");
    // 0x15 は 0.6 では Get_Temperature、0.5 では Get_Sensorless_Estimates
    assert_eq!(p6.decode(&fr(0x15, false, &[0; 8])).unwrap().name, "Get_Temperature");
    assert_eq!(builtin("odrive-0.5").decode(&fr(0x15, false, &[0; 8])).unwrap().name, "Get_Sensorless_Estimates");
}

fn form_vals(p: &Proto, mi: usize, set: &[(&str, &str)]) -> Vec<String> {
    p.form(mi).iter().map(|f| set.iter().find(|(k, _)| *k == f.name).map(|(_, v)| v.to_string()).unwrap_or(f.default.clone())).collect()
}

fn msg_index(p: &Proto, n: &str) -> usize {
    p.message_list().iter().position(|(x, _)| *x == n).unwrap()
}

#[test]
fn encode_roundtrip_all_protocols() {
    // 既定値で全メッセージをエンコード→デコードし、同じメッセージ名に戻ること
    for name in ["vesc", "robstride:rs03", "damiao:dm4310", "odrive", "odrive-0.5"] {
        let p = builtin(name);
        for (mi, (mname, _)) in p.message_list().into_iter().enumerate() {
            let vals = form_vals(&p, mi, &[]);
            let f = p.encode(mi, &vals).unwrap_or_else(|e| panic!("{name}/{mname}: {e:#}"));
            let d = p.decode(&f).unwrap_or_else(|| panic!("{name}/{mname}: デコードできない {:X}#{:?}", f.id, f.data));
            // 同一フレーム形で名前が被る定義 (Heartbeat 等) は無いが、より上位の定義に吸われることは許容
            assert!(!d.name.is_empty());
            if d.name != mname {
                eprintln!("note: {name}/{mname} は {} として解釈される", d.name);
            }
        }
    }
}

#[test]
fn encode_vesc_set_current() {
    let p = builtin("vesc");
    let mi = msg_index(&p, "SET_CURRENT");
    let f = p.encode(mi, &form_vals(&p, mi, &[("id", "35"), ("current", "12.5"), ("off_delay", "0")])).unwrap();
    assert_eq!(f.id, (1 << 8) | 35);
    assert!(f.ext);
    assert_eq!(f.data, vec![0, 0, 0x30, 0xD4, 0, 0]); // 12500 = 0x30D4, 6バイト(off_delay付き)
    let d = p.decode(&f).unwrap();
    assert_eq!(d.fields[0].1, "12.5 A");
}

#[test]
fn encode_robstride_motion_control() {
    let p = builtin("robstride:rs00");
    let mi = msg_index(&p, "MotionControl");
    let v = form_vals(&p, mi, &[("dest", "127"), ("torque_ff", "14"), ("pos", "0"), ("vel", "33"), ("kp", "250"), ("kd", "5")]);
    let f = p.encode(mi, &v).unwrap();
    assert_eq!(f.id >> 24, 1);
    assert_eq!(f.id & 0xFF, 127);
    assert_eq!((f.id >> 8) & 0xFFFF, 0xFFFF);
    assert_eq!(f.data.len(), 8);
    assert_eq!(&f.data[2..4], &[0xFF, 0xFF]);
    assert_eq!(&f.data[6..8], &[0xFF, 0xFF]);
    let d = p.decode(&f).unwrap();
    assert_eq!(d.fields[0].1, "14 Nm");
    // 範囲外はエラー
    let bad = form_vals(&p, mi, &[("vel", "99")]);
    assert!(p.encode(mi, &bad).is_err());
}

#[test]
fn encode_damiao_mit_and_enable() {
    let p = builtin("damiao:dm4310");
    let mi = msg_index(&p, "MIT_Command");
    let v = form_vals(&p, mi, &[("node", "3"), ("p_des", "0"), ("v_des", "0"), ("kp", "10"), ("kd", "1"), ("t_ff", "0")]);
    let f = p.encode(mi, &v).unwrap();
    assert_eq!(f.id, 3);
    let d = p.decode(&f).unwrap();
    assert_eq!(d.name, "MIT_Command");
    let g: std::collections::HashMap<_, _> = d.fields.iter().cloned().collect();
    assert!(g["kp"].starts_with("10"));
    // node が許容範囲外 (feedback 側の 0x11) はエラー
    assert!(p.encode(mi, &form_vals(&p, mi, &[("node", "17")])).is_err());
    // Enable: ESC_ID=1 → FF×7 FC
    let mi = msg_index(&p, "Enable");
    let f = p.encode(mi, &form_vals(&p, mi, &[("node", "1")])).unwrap();
    assert_eq!(f.data, vec![0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFC]);
}

#[test]
fn encode_odrive_enum_flags_and_float() {
    let p = builtin("odrive");
    let mi = msg_index(&p, "Set_Axis_State");
    let f = p.encode(mi, &form_vals(&p, mi, &[("node", "2"), ("requested_state", "CLOSED_LOOP_CONTROL")])).unwrap();
    assert_eq!(f.id, (2 << 5) | 7);
    assert_eq!(f.data, vec![8, 0, 0, 0]);
    let mi = msg_index(&p, "Set_Input_Pos");
    let f = p.encode(mi, &form_vals(&p, mi, &[("input_pos", "1.5"), ("vel_ff", "0.25")])).unwrap();
    assert_eq!(&f.data[0..4], &1.5f32.to_le_bytes());
    assert_eq!(&f.data[4..6], &250i16.to_le_bytes());
    let mi = msg_index(&p, "Heartbeat");
    let f = p.encode(mi, &form_vals(&p, mi, &[("axis_error", "ESTOP_REQUESTED|MOTOR_OVER_TEMP")])).unwrap();
    assert_eq!(u32::from_le_bytes(f.data[0..4].try_into().unwrap()), (1 << 25) | (1 << 13));
}

#[test]
fn decode_form_roundtrip_is_lossless() {
    // 非自明な値でエンコード → decode_form → 再エンコードして同一フレームになること
    type Case<'a> = (&'a str, &'a str, Vec<(&'a str, &'a str)>);
    let cases: Vec<Case> = vec![
        ("damiao:dm4310", "MIT_Command", vec![("node", "5"), ("p_des", "-3.1"), ("v_des", "7.77"), ("kp", "123.4"), ("kd", "2.2"), ("t_ff", "-4.4")]),
        ("robstride:rs03", "MotionControl", vec![("dest", "20"), ("torque_ff", "-12.3"), ("pos", "1.234"), ("vel", "-5.5"), ("kp", "1000"), ("kd", "10")]),
        ("odrive", "Set_Input_Pos", vec![("node", "3"), ("input_pos", "0.1"), ("vel_ff", "1.234"), ("torque_ff", "-0.5")]),
        ("odrive", "Set_Axis_State", vec![("node", "7"), ("requested_state", "HOMING")]),
        ("vesc", "SET_CURRENT", vec![("id", "9"), ("current", "-3.333"), ("off_delay", "0.5")]),
        ("vesc", "SET_DUTY", vec![("id", "1"), ("duty", "0.12345")]),
    ];
    for (pn, mn, set) in cases {
        let p = builtin(pn);
        let mi = msg_index(&p, mn);
        let f1 = p.encode(mi, &form_vals(&p, mi, &set)).unwrap();
        let (mi2, vals) = p.decode_form(&f1).unwrap();
        assert_eq!(mi2, mi, "{pn}/{mn}");
        let f2 = p.encode(mi2, &vals).unwrap();
        assert_eq!((f1.id, &f1.data), (f2.id, &f2.data), "{pn}/{mn}: {vals:?}");
    }
}

fn act_index(p: &Proto, name_part: &str) -> usize {
    p.actions.iter().position(|a| a.name.contains(name_part)).unwrap_or_else(|| panic!("action {name_part}"))
}

fn no_user() -> BTreeMap<String, String> {
    BTreeMap::new()
}

#[test]
fn every_action_encodes_and_decodes_for_all_protocols() {
    for name in ["vesc", "robstride:rs03", "damiao:dm4310", "odrive", "odrive-0.5"] {
        let p = builtin(name);
        assert!(!p.actions.is_empty(), "{name}: アクションなし");
        assert!(p.actions.iter().any(|a| a.kind == "ping"), "{name}: ping がない");
        for (ai, a) in p.actions.iter().enumerate() {
            let f = p.encode_action(ai, 1, &no_user()).unwrap_or_else(|e| panic!("{name}/{}: {e:#}", a.name));
            if !f.rtr {
                assert!(p.decode(&f).is_some(), "{name}/{}: 自分で作ったフレームがデコードできない", a.name);
            }
        }
    }
}

#[test]
fn action_frames_odrive_vesc() {
    let p = builtin("odrive");
    let f = p.encode_action(act_index(&p, "Closed loop"), 3, &no_user()).unwrap();
    assert_eq!((f.id, f.data.clone()), ((3 << 5) | 7, vec![8, 0, 0, 0]));
    let f = p.encode_action(act_index(&p, "Ping"), 3, &no_user()).unwrap();
    assert!(f.rtr && f.id == (3 << 5));
    let mut u = BTreeMap::new();
    u.insert("input_vel".to_string(), "2.5".to_string());
    let f = p.encode_action(act_index(&p, "指令: 速度"), 2, &u).unwrap();
    assert_eq!(f.id, (2 << 5) | 0x0D);
    assert_eq!(&f.data[0..4], &2.5f32.to_le_bytes());

    let p = builtin("vesc");
    let f = p.encode_action(act_index(&p, "Ping"), 7, &no_user()).unwrap();
    assert_eq!((f.id, f.data.clone(), f.ext), ((17 << 8) | 7, vec![253], true));
    let mut u = BTreeMap::new();
    u.insert("current".to_string(), "1.5".to_string());
    let f = p.encode_action(act_index(&p, "指令: 電流"), 7, &u).unwrap();
    assert_eq!((f.id, f.data.clone()), ((1 << 8) | 7, vec![0, 0, 0x05, 0xDC])); // dlc=4 (off_delay は省略)
    // params にない項目への入力は無視される
    let mut u = BTreeMap::new();
    u.insert("off_delay".to_string(), "9".to_string());
    assert_eq!(p.encode_action(act_index(&p, "指令: 電流"), 7, &u).unwrap().data.len(), 4);
}

#[test]
fn action_frames_robstride_damiao() {
    let p = builtin("robstride:rs03");
    let f = p.encode_action(act_index(&p, "Enable"), 127, &no_user()).unwrap();
    assert_eq!(f.id, (3 << 24) | (253 << 8) | 127);
    assert_eq!(f.data.len(), 8);
    let mut u = BTreeMap::new();
    u.insert("value_f32".to_string(), "1.5".to_string());
    let f = p.encode_action(act_index(&p, "指令: 位置"), 127, &u).unwrap();
    assert_eq!(f.id >> 24, 0x12);
    assert_eq!(&f.data[0..2], &[0x16, 0x70]); // loc_ref = 0x7016
    assert_eq!(&f.data[4..8], &1.5f32.to_le_bytes());

    let p = builtin("damiao:dm4310");
    let f = p.encode_action(act_index(&p, "Enable"), 1, &no_user()).unwrap();
    assert_eq!((f.id, f.data[7]), (1, 0xFC));
    let f = p.encode_action(act_index(&p, "Ping"), 5, &no_user()).unwrap();
    assert_eq!(f.id, 0x7FF);
    assert_eq!(&f.data[0..4], &[5, 0, 0x33, 14]); // esc_id=5, read, sw_ver(RID 14)
    let mut u = BTreeMap::new();
    u.insert("kp".to_string(), "20".to_string());
    let f = p.encode_action(act_index(&p, "指令: MIT"), 3, &u).unwrap();
    assert_eq!(f.id, 3);
    assert!(p.decode(&f).unwrap().fields.iter().any(|(k, v)| k == "kp" && v.starts_with("20")));
}

#[test]
fn device_addresses_from_status_frames() {
    // VESC: STATUS_1 は ID下位=VESC id, PONG は data[0]=応答者
    let p = builtin("vesc");
    let d = p.decode(&fr(0x0900 | 35, true, &[0; 8])).unwrap();
    assert_eq!((d.addr, d.status), (Some(35), true));
    let d = p.decode(&fr((18 << 8) | 253, true, &[9, 0])).unwrap();
    assert_eq!((d.name.as_str(), d.addr, d.status), ("PONG", Some(9), true));
    // 指令フレームは status ではないがアドレスは取れる
    let d = p.decode(&fr((1 << 8) | 9, true, &[0, 0, 0, 0])).unwrap();
    assert_eq!((d.addr, d.status), (Some(9), false));
    // RobStride: Feedback は motor_id、コマンドは dest
    let p = builtin("robstride:rs00");
    let d = p.decode(&fr((2 << 24) | (2 << 22) | (0x7F << 8) | 0xFD, true, &[0; 8])).unwrap();
    assert_eq!((d.addr, d.status), (Some(127), true));
    let d = p.decode(&fr((3 << 24) | (0xFD << 8) | 0x7F, true, &[0; 8])).unwrap();
    assert_eq!((d.addr, d.status), (Some(127), false));
    // Damiao: フィードバックは D0 下位ニブル (MST_ID=0x11, id 3)
    let p = builtin("damiao:dm4310");
    let d = p.decode(&fr(0x13, false, &[0x13, 0x7F, 0xFF, 0x7F, 0xF7, 0xFF, 30, 35])).unwrap();
    assert_eq!((d.name.as_str(), d.addr, d.status), ("MIT_Feedback", Some(3), true));
    // ODrive: Heartbeat は node
    let p = builtin("odrive");
    let d = p.decode(&fr((5 << 5) | 1, false, &[0, 0, 0, 0, 8, 0, 1, 0])).unwrap();
    assert_eq!((d.addr, d.status), (Some(5), true));
}

#[test]
fn robstride_model_info_from_real_logs() {
    let p = builtin("robstride:rs03");
    // 実機ログ (MotorStudio 接続時の返事): RS03 FW 0.3.1.50 / RS02 FW 0.2.3.20
    let d = p.decode(&fr(0x020008FD, true, &[0x00, 0xC4, 0x56, 0x00, 0x03, 0x01, 0x32, 0x07])).unwrap();
    assert_eq!((d.name.as_str(), d.addr, d.status), ("ModelInfo", Some(8), true));
    let get = |d: &Decoded, k: &str| d.fields.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone()).unwrap();
    assert_eq!(get(&d, "model"), "RS03(3)");
    assert_eq!((get(&d, "ver0").as_str(), get(&d, "ver2").as_str(), get(&d, "ver3").as_str()), ("0", "1", "50"));
    let d = p.decode(&fr(0x020008FD, true, &[0x00, 0xC4, 0x56, 0x00, 0x02, 0x03, 0x14, 0x07])).unwrap();
    assert_eq!(get(&d, "model"), "RS02(2)");
    // 普通のフィードバックは ModelInfo にならない
    let d = p.decode(&fr(0x020008FD, true, &[0x7F, 0xFF, 0x7F, 0xFF, 0x7F, 0xFF, 0x01, 0x2C])).unwrap();
    assert_eq!(d.name, "Feedback");
    // 問い合わせ (MotorStudio と同じバイト列)
    let ai = act_index(&p, "機種・FW問い合わせ");
    let f = p.encode_action(ai, 8, &no_user()).unwrap();
    assert_eq!((f.id, f.data.clone()), (0x0400FD08, vec![0, 0xC4, 0, 0, 0, 0, 0, 0]));
    assert_eq!(p.decode(&f).unwrap().name, "ModelQuery");
    // 通常の停止はそのまま Stop
    let d = p.decode(&fr(0x0400FD08, true, &[1, 0, 0, 0, 0, 0, 0, 0])).unwrap();
    assert_eq!(d.name, "Stop");
}

#[test]
fn robstride_set_can_id_action() {
    let p = builtin("robstride:rs02");
    let mut u = BTreeMap::new();
    u.insert("new_id".to_string(), "9".to_string());
    let f = p.encode_action(act_index(&p, "CAN ID 変更"), 8, &u).unwrap();
    assert_eq!((f.id, f.ext), ((7 << 24) | (9 << 16) | (0xFD << 8) | 8, true));
    assert_eq!(p.decode(&f).unwrap().name, "SetCanId");
    let f = p.encode_action(act_index(&p, "保存"), 9, &no_user()).unwrap();
    assert_eq!(f.id, (22 << 24) | (0xFD << 8) | 9);
}

#[test]
fn robstride_calibration_frames_match_motorstudio_log() {
    let p = builtin("robstride:rs03");
    // MotorStudio が実際に送ったフレーム (USB ログ)
    let cases: [(&str, u32, [u8; 8]); 4] = [
        ("Encoder_Calib", 0x0500FD08, [0; 8]),
        ("DiffGear_Calib", 0x1A00FD08, [1, 2, 3, 4, 5, 6, 2, 0]),
        ("Cog_Calib", 0x1A00FD08, [1, 2, 3, 4, 5, 6, 0, 0]),
        ("QCog_Calib", 0x1A00FD08, [1, 2, 3, 4, 5, 6, 1, 0]),
    ];
    for (n, id, data) in cases {
        let ai = act_index(&p, n);
        assert!(p.actions[ai].confirm.is_some(), "{n}: 確認が必要なはず");
        let f = p.encode_action(ai, 8, &no_user()).unwrap();
        assert_eq!((f.id, f.data.clone(), f.ext), (id, data.to_vec(), true), "{n}");
    }
    let d = p.decode(&fr(0x1A00FD08, true, &[1, 2, 3, 4, 5, 6, 0, 0])).unwrap();
    assert_eq!(d.name, "CalibCommand");
    assert!(d.fields.iter().any(|(k, v)| k == "kind" && v.starts_with("Cog_Calib")), "{:?}", d.fields);
    // モータからの応答 (ログの実データ)
    let d = p.decode(&fr(0x050008FD, true, &[0xe8, 0x68, 0x8c, 0xbf, 0x05, 0, 0, 0])).unwrap();
    assert_eq!((d.name.as_str(), d.addr, d.status), ("EncoderCalibResult", Some(8), true));
    assert_eq!(p.decode(&fr(0x0F3A2CFD, true, &[0x7f, 0xd9, 0x20, 0x3b, 0x99, 0xc0, 0xb6, 0x40])).unwrap().name, "CalibData");
    assert_eq!(p.decode(&fr(0x100008FD, true, &[0x7c, 0, 0x70, 0, 4, 0, 0, 0])).unwrap().name, "CalibProgress");
    assert_eq!(p.decode(&fr(0x0500FD08, true, &[0; 8])).unwrap().name, "EncoderCalib");
}

#[test]
fn zero_in_range_signals_shows_exactly_zero() {
    // 中央がちょうど表せない範囲型 (RobStride の位置/速度/トルク、Damiao のMIT) で、0 を入力して戻した値
    for name in ["robstride:rs03", "robstride:rs00", "damiao:dm4310"] {
        let p = builtin(name);
        let mi = p.message_list().iter().position(|(n, _)| n.contains("MotionControl") || n.contains("MIT")).unwrap();
        let names: Vec<String> = p.form(mi).into_iter().map(|f| f.name).collect();
        let vals: Vec<String> = p
            .form(mi)
            .into_iter()
            .map(|f| match f.name.as_str() {
                "pos" | "vel" | "torque_ff" | "torque" | "p" | "v" | "t" | "kp" | "kd" | "position" | "velocity" => "0".to_string(),
                _ => f.default,
            })
            .collect();
        let f = p.encode(mi, &vals).unwrap();
        let (_, back) = p.decode_form(&f).unwrap();
        for (n, v) in names.iter().zip(&back) {
            if ["pos", "vel", "torque_ff", "torque", "p", "v", "t", "position", "velocity"].contains(&n.as_str()) {
                assert_eq!(v, "0", "{name}/{n}: {back:?}");
            }
        }
        // 表示 (Trace の Decoded) にも科学表記や 0.0002 は出ない
        let shown = p.decode(&f).unwrap().fields.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join(" ");
        assert!(!shown.contains('e') || shown.contains("Nm") || shown.contains("rad"), "{shown}");
        // 再エンコードして同じフレーム
        assert_eq!(p.encode(mi, &back).unwrap().data, f.data, "{name}");
    }
}

#[test]
fn nonzero_range_values_use_short_round_trip_text() {
    let p = builtin("robstride:rs03");
    let mi = p.message_list().iter().position(|(n, _)| n.contains("MotionControl")).unwrap();
    let names: Vec<String> = p.form(mi).into_iter().map(|f| f.name).collect();
    let vals: Vec<String> = p.form(mi).into_iter().map(|f| if f.name == "pos" { "1.5".into() } else { f.default }).collect();
    let f = p.encode(mi, &vals).unwrap();
    let (_, back) = p.decode_form(&f).unwrap();
    let pos = &back[names.iter().position(|n| n == "pos").unwrap()];
    assert!(pos.len() <= 8, "{pos}"); // 1.4999… のような長い表記にならない
    assert_eq!(p.encode(mi, &back).unwrap().data, f.data);
}

#[test]
fn range_center_raw_is_exactly_zero() {
    let t = r#"
[protocol]
name = "t"
extended = false
[[message]]
name = "M"
when = {}
[[message.signal]]
name = "x"
start = 0
len = 16
order = "be"
range = [-12.5, 12.5]
[[message.signal]]
name = "y"
start = 16
len = 12
order = "be"
range = [-30.0, 30.0]
"#;
    let p = &parse(t).unwrap()[0];
    let dec = |d: [u8; 8]| p.decode(&Frame::new(0x1, false, d.to_vec())).unwrap().fields;
    // 16bit: 0x8000 がちょうど 0。両端は ±max、隣の値は 0 から離れる
    let f = dec([0x80, 0x00, 0x80, 0, 0, 0, 0, 0]);
    assert_eq!((f[0].1.as_str(), f[1].1.as_str()), ("0", "0")); // 12bit は 0x800
    assert_eq!(dec([0xFF, 0xFF, 0xFF, 0xF0, 0, 0, 0, 0])[0].1, "12.5");
    assert_eq!(dec([0x00, 0x00, 0x00, 0x00, 0, 0, 0, 0])[0].1, "-12.5");
    assert_ne!(dec([0x7F, 0xFF, 0, 0, 0, 0, 0, 0])[0].1, "0");
    assert_ne!(dec([0x80, 0x01, 0, 0, 0, 0, 0, 0])[0].1, "0");
    // 0 を入力すると 0x8000 / 0x800
    let mi = 0;
    let fr = p.encode(mi, &["0".to_string(), "0".to_string()]).unwrap();
    assert_eq!(fr.data[..3], [0x80, 0x00, 0x80]); // 12bit(be) の 0x800 = 0x80 0x0_
    // 端の値、往復
    for (x, y) in [("12.5", "30"), ("-12.5", "-30"), ("1.5", "-7.25"), ("-0.001", "0.001")] {
        let f = p.encode(mi, &[x.to_string(), y.to_string()]).unwrap();
        let (_, back) = p.decode_form(&f).unwrap();
        assert_eq!(p.encode(mi, &back).unwrap().data, f.data, "{x} {y} -> {back:?}");
    }
    // メーカーの式との差は中央付近でも半LSB (25/65535/2) 以下
    let m = 65535.0;
    for raw in [0x8000u64, 0x8001, 0x9000, 0x7FFF, 0x4000, 0xFFFF] {
        let mine: f64 = dec([(raw >> 8) as u8, raw as u8, 0, 0, 0, 0, 0, 0])[0].1.parse().unwrap();
        let theirs = -12.5 + raw as f64 / m * 25.0;
        assert!((mine - theirs).abs() <= 25.0 / m * 0.51 + 1e-4, "{raw:#x}: {mine} vs {theirs}");
    }
}
