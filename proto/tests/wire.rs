//! The wire contract, checked against `proto/ferry.proto` itself:
//!
//! - every field and enum value keeps its number and type (`PINNED`), and every new one must be
//!   added there, so a renumbered, retyped or reused field fails CI instead of breaking apps;
//! - every message has an example in `testvectors/proto.json` (bytes plus proto3 JSON) that
//!   Kotlin and Swift decoders can check against; the generated Rust types must round-trip it.
//!
//! After adding a field: add its line to `PINNED`, then regenerate the vectors with
//! `FERRY_UPDATE_VECTORS=1 cargo test -p ferry-proto --test wire`.

use std::collections::BTreeMap;
use std::path::PathBuf;

use ferry_proto::v1::*;
use prost::Message as _;
use prost_reflect::{
    Cardinality, DescriptorPool, DynamicMessage, FieldDescriptor, Kind, MessageDescriptor, Value,
};

const PACKAGE: &str = "ferry.v1";

fn pool() -> DescriptorPool {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("proto");
    let fds = protox::compile([dir.join("ferry.proto")], [&dir]).expect("compile ferry.proto");
    DescriptorPool::from_file_descriptor_set(fds).expect("descriptor pool")
}

fn short(full: &str) -> &str {
    full.strip_prefix(PACKAGE)
        .and_then(|s| s.strip_prefix('.'))
        .unwrap_or(full)
}

fn kind_name(k: &Kind) -> String {
    match k {
        Kind::Message(m) => short(m.full_name()).to_string(),
        Kind::Enum(e) => short(e.full_name()).to_string(),
        other => format!("{other:?}").to_lowercase(),
    }
}

/// One line per field, enum value and reserved number, as written in `PINNED`.
fn schema_lines(pool: &DescriptorPool) -> Vec<String> {
    let mut lines = Vec::new();
    for m in pool.all_messages().filter(|m| m.package_name() == PACKAGE) {
        let name = short(m.full_name());
        for f in m.fields() {
            let repeated = if f.cardinality() == Cardinality::Repeated {
                "repeated "
            } else {
                ""
            };
            let oneof = f
                .containing_oneof()
                .map(|o| format!(" (oneof {})", o.name()))
                .unwrap_or_default();
            lines.push(format!(
                "{name}.{} = {} {repeated}{}{oneof}",
                f.name(),
                f.number(),
                kind_name(&f.kind())
            ));
        }
        for r in m.reserved_ranges() {
            for n in r {
                lines.push(format!("{name} reserved {n}"));
            }
        }
    }
    for e in pool.all_enums().filter(|e| e.package_name() == PACKAGE) {
        for v in e.values() {
            lines.push(format!(
                "{}.{} = {}",
                short(e.full_name()),
                v.name(),
                v.number()
            ));
        }
    }
    lines.sort();
    lines
}

/// Never edit or remove a line; add one for each new field, enum value or reserved number.
const PINNED: &str = include_str!("field_numbers.txt");

#[test]
fn every_field_keeps_its_number_and_type() {
    let now = schema_lines(&pool());
    let pinned: Vec<&str> = PINNED
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .collect();
    let changed: Vec<&&str> = pinned
        .iter()
        .filter(|l| !now.iter().any(|n| n == **l))
        .collect();
    assert!(
        changed.is_empty(),
        "fields renumbered, retyped or removed (wire break, never do this):\n{changed:#?}"
    );
    let new: Vec<&String> = now
        .iter()
        .filter(|n| !pinned.contains(&n.as_str()))
        .collect();
    assert!(
        new.is_empty(),
        "new fields: add these lines to proto/tests/field_numbers.txt:\n{}",
        new.iter()
            .map(|s| s.as_str())
            .collect::<Vec<_>>()
            .join("\n")
    );
    // A pinned number may not be both a field and reserved, or used twice in one message.
    let mut seen = BTreeMap::new();
    for l in &now {
        let (msg, num) = match l.split_once(" reserved ") {
            Some((m, n)) => (m.to_string(), n.to_string()),
            None => {
                let (lhs, rhs) = l.split_once(" = ").unwrap();
                let msg = lhs.rsplit_once('.').unwrap().0.to_string();
                (msg, rhs.split(' ').next().unwrap().to_string())
            }
        };
        if let Some(prev) = seen.insert((msg, num), l.clone()) {
            panic!("number used twice: {prev} / {l}");
        }
    }
}

// --- Shared test vectors -------------------------------------------------------------------

/// Deterministic sample for a field: non-default, so every field appears on the wire.
fn sample(f: &FieldDescriptor, depth: usize) -> Option<Value> {
    let n = f.number();
    let one = |kind: &Kind| -> Option<Value> {
        Some(match kind {
            Kind::String => Value::String(format!("{}·{}", f.name(), n)),
            Kind::Bytes => Value::Bytes(vec![n as u8; 4].into()),
            Kind::Bool => Value::Bool(true),
            Kind::Uint32 | Kind::Fixed32 => Value::U32(100 + n),
            Kind::Uint64 | Kind::Fixed64 => Value::U64(1_000_000_000_000 + u64::from(n)),
            Kind::Int32 | Kind::Sint32 | Kind::Sfixed32 => Value::I32(-(n as i32)),
            Kind::Int64 | Kind::Sint64 | Kind::Sfixed64 => {
                Value::I64(1_700_000_000_000 + i64::from(n))
            }
            Kind::Float => Value::F32(n as f32 + 0.5),
            Kind::Double => Value::F64(f64::from(n) + 0.25),
            Kind::Enum(e) => Value::EnumNumber(e.values().map(|v| v.number()).max().unwrap_or(0)),
            Kind::Message(m) => {
                if depth >= 3 {
                    return None;
                }
                Value::Message(filled(m, depth + 1, None))
            }
        })
    };
    let v = one(&f.kind())?;
    Some(if f.is_list() {
        Value::List(vec![v.clone(), v])
    } else {
        v
    })
}

/// Every non-oneof field set; in a oneof, only `pick` (if any).
fn filled(m: &MessageDescriptor, depth: usize, pick: Option<&FieldDescriptor>) -> DynamicMessage {
    let mut msg = DynamicMessage::new(m.clone());
    for f in m.fields() {
        let in_oneof = f.containing_oneof().is_some();
        if in_oneof && pick.is_none_or(|p| p.number() != f.number()) {
            continue;
        }
        if let Some(v) = sample(&f, depth) {
            msg.set_field(&f, v);
        }
    }
    msg
}

/// Decodes `bytes` with the generated Rust type named `name` and encodes it again.
fn rust_roundtrip(name: &str, bytes: &[u8]) -> Vec<u8> {
    macro_rules! types {
        ($($t:ident)*) => {
            match name {
                $(stringify!($t) => $t::decode(bytes).expect(name).encode_to_vec(),)*
                _ => panic!("no generated Rust type listed for {name}: add it to types! in tests/wire.rs"),
            }
        };
    }
    types!(Hello PairHello PairConfirm PakeMsg FileItem Offer ItemAccept OfferReply DataHeader ItemDone
        ItemResult Event NotifButton Notification NotificationRemoved NotificationAction Clipboard
        NowPlaying MediaCommand Battery Ring Link SmsThreadsRequest SmsThread SmsThreads
        SmsMessagesRequest SmsMessage SmsMessages SmsSend SmsMarkRead PhoneRunning SmsRead Call
        CallCommand CallDial CallLogRequest CallEntry CallLog FsListRequest FsEntry FsList FsGet
        WifiNetwork Dnd LinkInfo Control PeerSettings UpgradeRequest UpgradeOffer UpgradeResult
        UpgradeClose Manifest Entry ManifestReply EntryReply PackHeader EntryResult BatchDone Code ClipboardItem
        Representation PhoneLinkState MigrateReport MigrateMoved MigrateSkipped CommandListRequest
        SavedCommand CommandList RunCommand CommandResult HotspotDetails HotspotRequest PhotoListRequest
        Photo PhotoList PhotoGet CaptureRequest CaptureResult UnlockEnroll UnlockRequest UnlockAnswer)
}

fn vectors() -> serde_json::Value {
    let pool = pool();
    let mut out = Vec::new();
    let mut messages: Vec<MessageDescriptor> = pool
        .all_messages()
        .filter(|m| m.package_name() == PACKAGE)
        .collect();
    messages.sort_by(|a, b| a.full_name().cmp(b.full_name()));
    for m in messages {
        // A message with a oneof gets one case per oneof field, so each variant is covered.
        let picks: Vec<Option<FieldDescriptor>> = {
            let oneof: Vec<FieldDescriptor> = m
                .fields()
                .filter(|f| f.containing_oneof().is_some())
                .collect();
            if oneof.is_empty() {
                vec![None]
            } else {
                oneof.into_iter().map(Some).collect()
            }
        };
        for pick in picks {
            let msg = filled(&m, 0, pick.as_ref());
            let bytes = msg.encode_to_vec();
            let json = serde_json::to_value(&msg).expect("proto3 JSON");
            let mut case = serde_json::Map::new();
            case.insert("message".into(), short(m.full_name()).into());
            if let Some(p) = &pick {
                case.insert("case".into(), p.name().into());
            }
            case.insert("hex".into(), hex::encode(&bytes).into());
            case.insert("json".into(), json);
            out.push(serde_json::Value::Object(case));
        }
    }
    serde_json::json!({
        "about": "One example of every ferry.v1 message: protobuf bytes (hex) and the proto3 JSON \
                  mapping of the same message. Generated by proto/tests/wire.rs; do not edit by hand.",
        "package": PACKAGE,
        "cases": out,
    })
}

fn vectors_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../testvectors/proto.json")
}

#[test]
fn proto_vectors_match_the_schema_and_rust() {
    let want = vectors();
    let text = serde_json::to_string_pretty(&want).unwrap() + "\n";
    if std::env::var_os("FERRY_UPDATE_VECTORS").is_some() {
        std::fs::write(vectors_path(), &text).unwrap();
    }
    let on_disk = std::fs::read_to_string(vectors_path())
        .expect("testvectors/proto.json missing: run with FERRY_UPDATE_VECTORS=1");
    assert!(
        on_disk == text,
        "testvectors/proto.json is out of date with ferry.proto: run \
         FERRY_UPDATE_VECTORS=1 cargo test -p ferry-proto --test wire, and review the diff"
    );
    let pool = pool();
    for case in want["cases"].as_array().unwrap() {
        let name = case["message"].as_str().unwrap();
        let bytes = hex::decode(case["hex"].as_str().unwrap()).unwrap();
        // The generated Rust types read every field and write the same bytes back.
        assert_eq!(
            hex::encode(rust_roundtrip(name, &bytes)),
            hex::encode(&bytes),
            "{case}"
        );
        // The JSON form decodes to the same message.
        let desc = pool
            .get_message_by_name(&format!("{PACKAGE}.{name}"))
            .unwrap();
        let from_json = DynamicMessage::deserialize(desc, case["json"].clone()).unwrap();
        assert_eq!(from_json.encode_to_vec(), bytes, "{case}");
    }
}

/// Every message the generated code knows is in the vectors (guards the `types!` list too).
#[test]
fn every_message_has_a_vector() {
    let names: Vec<String> = pool()
        .all_messages()
        .filter(|m| m.package_name() == PACKAGE)
        .map(|m| short(m.full_name()).to_string())
        .collect();
    let v = vectors();
    for n in names {
        assert!(
            v["cases"]
                .as_array()
                .unwrap()
                .iter()
                .any(|c| c["message"] == n.as_str()),
            "{n} has no vector"
        );
        // panics if the Rust type isn't listed
        rust_roundtrip(&n, &[]);
    }
}
