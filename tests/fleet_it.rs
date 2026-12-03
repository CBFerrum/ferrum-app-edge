//! Many devices at once: finding them, adding them, asking them, and how the fleet stands.

mod support;

use chrono::Utc;
use ferrum_kernel::{Ctx, Error};
use ferrum_ops::contract::telemetry::{Class, Quality};
use ferrum_ops::contract::{Lifecycle, Measurement};
use ferrum_ops::{devices, telemetry};
use serde_json::{Value, json};
use sha2::Digest;
use support::*;
use uuid::Uuid;

#[test]
fn a_fleet_at_once() {
    run(scenario());
}

fn codes(listing: &Value) -> Vec<String> {
    listing["devices"].as_array().unwrap().iter().map(|d| d["code"].as_str().unwrap().to_string()).collect()
}

async fn scenario() {
    let t = workspace("fleet").await;
    let engineer = t.person("eng@fleet.test", &["Edge Engineer", "Ops Manager"]).await;
    let viewer = t.person("view@fleet.test", &["Edge Viewer"]).await;
    let north = id_of(&t.insert("Site", json!({"site_name": "North", "site_code": "north"})).await);
    gateway(&t, "GW-N", north, 1).await;
    let definition = id_of(&t.insert("DeviceDefinition", json!({"definition_name": "press", "body": "name: press\nconnect: tcp://x:1\n"})).await);
    let hall = id_of(&t.insert("EdgeAsset", json!({"asset_name": "Hall", "asset_type": "Building", "site": north})).await);
    let room = id_of(&t.insert("EdgeAsset", json!({"asset_name": "Cold room", "asset_type": "Room", "parent": hall})).await);

    // ───── many at once, each row on its own ─────
    let csv = "code,name,kind,site,gateway,definition,tags,address\n\
               PRESS-1,\"Press, big\",Machine,north,GW-N,press,line-1;hot,tcp://10.0.0.1:9100\n\
               PRESS-2,Press two,Machine,north,GW-N,press,line-1,\n\
               SENSOR-1,Sensor,,north,,,line-2,\n\
               PRESS-1,Twice,Machine,,,,,\n\
               ,No code,,,,,,\n\
               PRESS-3,Nowhere,Machine,mars,,,,\n";
    let done = t.api(&engineer, "POST", "/devices/import", json!({"csv": csv, "tokens": true})).await.unwrap();
    assert_eq!(done["created"], 3, "{done}");
    let failed = done["failed"].as_array().unwrap();
    assert_eq!(failed.iter().map(|f| f["line"].as_i64().unwrap()).collect::<Vec<_>>(), [5, 6, 7], "{done}");
    assert!(failed[2]["why"].as_str().unwrap().contains("mars"), "it says what it could not find");
    let token = done["tokens"][0]["token"].as_str().unwrap();
    assert_eq!(done["tokens"].as_array().unwrap().len(), 3);
    assert!(t.api(&viewer, "POST", "/devices/import", json!({"csv": csv})).await.is_err(), "adding devices is an engineer's");
    assert!(t.api(&engineer, "POST", "/devices/import", json!({"csv": "name\nx"})).await.is_err(), "it has to say what its columns are");

    // A token given here is a token that works.
    let mut headers = serde_json::Map::new();
    headers.insert("x-ferrum-device-token".into(), json!(token));
    let site = t.k.hooks.site("edge").unwrap().clone();
    let answer = site.handle(&t.k, request(&t, None, "POST", "/ingest", headers, json!({"values": {"temp.c": 21}}).to_string().into_bytes())).await.unwrap();
    assert_eq!(answer.status, 200, "{}", String::from_utf8_lossy(&answer.body));

    // ───── finding them ─────
    let tagged = t.get(&viewer, "/devices", json!({"tag": "line-1"})).await.unwrap();
    assert_eq!(codes(&tagged), ["PRESS-1", "PRESS-2"]);
    assert_eq!(codes(&t.get(&viewer, "/devices", json!({"tag": "HOT"})).await.unwrap()), ["PRESS-1"], "a tag is one of the list, in any case");
    assert_eq!(codes(&t.get(&viewer, "/devices", json!({"tag": "line"})).await.unwrap()), Vec::<String>::new(), "and all of it");
    assert_eq!(codes(&t.get(&viewer, "/devices", json!({"definition": definition.to_string()})).await.unwrap()), ["PRESS-1", "PRESS-2"]);
    assert_eq!(codes(&t.get(&viewer, "/devices", json!({"q": "sensor"})).await.unwrap()), ["SENSOR-1"]);

    let press1 = press(&t, "PRESS-1").await;
    let sensor = press(&t, "SENSOR-1").await;
    t.k.update(&engineer, "Device", sensor, obj(json!({"edge_asset": room})), None).await.unwrap();
    assert_eq!(codes(&t.get(&viewer, "/devices", json!({"asset": hall.to_string()})).await.unwrap()), ["SENSOR-1"], "an asset takes in what is inside it");

    let heard = t.get(&viewer, "/devices", json!({"q": "PRESS-1"})).await.unwrap();
    assert!(heard["devices"][0]["last_seen"].is_string(), "it was just heard: {heard}");
    let silent = t.get(&viewer, "/devices", json!({"q": "PRESS-2"})).await.unwrap();
    assert_eq!(silent["devices"][0]["last_seen"], Value::Null);

    // ───── asking them ─────
    for code in ["PRESS-1", "PRESS-2"] {
        let id = press(&t, code).await;
        devices::set_lifecycle(&t.k, &t.admin, id, Lifecycle::Claimed, "ours").await.unwrap();
        devices::set_lifecycle(&t.k, &t.admin, id, Lifecycle::Provisioned, "reachable").await.unwrap();
    }
    let nothing = t.api(&engineer, "POST", "/fleet/command", json!({"select": {}, "operation": "fan.start"})).await;
    assert!(format!("{nothing:?}").contains("say which devices"), "nothing chosen is not everything: {nothing:?}");
    // Who may ask is the ledger's to say, for each device: a viewer holds no dispatch role.
    let refused = t.api(&viewer, "POST", "/fleet/command", json!({"select": {"tag": "line-1"}, "operation": "fan.start"})).await.unwrap();
    let each = refused["outcomes"].as_array().unwrap();
    assert!(each.len() == 2 && each.iter().all(|o| o["refused"].as_str().is_some_and(|w| w.contains("Ops Dispatcher"))), "a viewer asks nothing: {refused}");
    let mut tx = t.tx().await;
    let issued: i64 = sqlx::query_scalar("select count(*) from op_command where tenant_id = $1").bind(t.tenant).fetch_one(&mut *tx).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(issued, 0, "and nothing is written");
    let asked =
        t.api(&engineer, "POST", "/fleet/command", json!({"select": {"tag": "line-1"}, "operation": "fan.start", "payload": {"speed": 2}})).await.unwrap();
    let outcomes = asked["outcomes"].as_array().unwrap();
    assert_eq!(outcomes.len(), 2, "{asked}");
    assert!(outcomes.iter().all(|o| o["refused"].is_string() || o["command"].is_string()), "each says how it went: {asked}");

    let set = t.api(&engineer, "POST", "/fleet/desired", json!({"select": {"ids": [press1]}, "key": "limit", "value": 80})).await.unwrap();
    assert!(set["outcomes"][0]["refused"].as_str().unwrap().contains("takes no work"), "{set}");
    let wanted = "select desired from edge_attribute where tenant_id = $1 and device_id = $2 and key = 'limit'";
    let mut tx = t.tx().await;
    let kept: Option<Value> = sqlx::query_scalar(wanted).bind(t.tenant).bind(press1).fetch_optional(&mut *tx).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(kept, None, "what could not be asked for is not left standing");
    t.k.update(&engineer, "Device", press1, obj(json!({"operations": [{"operation": "fan.start"}, {"operation": "set.limit"}]})), None).await.unwrap();
    for to in [Lifecycle::Commissioned, Lifecycle::Active] {
        devices::set_lifecycle(&t.k, &t.admin, press1, to, "in service").await.unwrap();
    }
    let set = t.api(&engineer, "POST", "/fleet/desired", json!({"select": {"ids": [press1]}, "key": "limit", "value": 80})).await.unwrap();
    assert!(set["outcomes"][0]["command"].is_string(), "{set}");
    let asked = t.api(&engineer, "POST", "/fleet/command", json!({"select": {"tag": "line-1"}, "operation": "fan.start"})).await.unwrap();
    let states: Vec<bool> = asked["outcomes"].as_array().unwrap().iter().map(|o| o["command"].is_string()).collect();
    assert_eq!(states, [true, false], "one in service is asked and one that is not says why: {asked}");
    let mut tx = t.tx().await;
    let kept: Option<Value> = sqlx::query_scalar(wanted).bind(t.tenant).bind(press1).fetch_optional(&mut *tx).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(kept, Some(json!(80)));

    // ───── by the clock ─────
    let every = json!({"schedule_name": "Wipe", "every_minutes": 5, "operation": "fan.start", "tag": "line-1"});
    let schedule = id_of(&t.k.insert(&engineer, "EdgeSchedule", obj(every.clone())).await.unwrap());
    let both =
        t.k.insert(&engineer, "EdgeSchedule", obj(json!({"schedule_name": "Both", "every_minutes": 5, "at_time": "08:00", "operation": "x", "tag": "a"})))
            .await;
    assert!(format!("{both:?}").contains("not both"), "{both:?}");
    let aimless = t.k.insert(&engineer, "EdgeSchedule", obj(json!({"schedule_name": "Everything", "every_minutes": 5, "operation": "x"}))).await;
    assert!(format!("{aimless:?}").contains("which devices"), "{aimless:?}");
    ferrum_app_edge::schedules::run(&t.k, &t.system()).await.unwrap();
    let doc = t.k.get(&t.admin, "EdgeSchedule", schedule, false).await.unwrap();
    assert!(doc["last_result"].as_str().unwrap().contains("1 asked"), "{doc:?}");
    let mut tx = t.tx().await;
    let (state, kind): (String, String) = sqlx::query_as("select state, issued_kind from op_command where tenant_id = $1 and workflow_id = $2")
        .bind(t.tenant)
        .bind(format!("schedule:{schedule}"))
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert_eq!((state.as_str(), kind.as_str()), ("Proposed", "automation"), "with no envelope, it waits for a person");
    ferrum_app_edge::schedules::run(&t.k, &t.system()).await.unwrap();
    let mut tx = t.tx().await;
    let times: i64 = sqlx::query_scalar("select count(*) from op_command where tenant_id = $1 and workflow_id = $2")
        .bind(t.tenant)
        .bind(format!("schedule:{schedule}"))
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(times, 1, "not again until it is due");

    // ───── a device claimed by whoever holds it ─────
    let claimed = id_of(&t.insert("Device", json!({"device_name": "New", "device_code": "NEW-1", "kind": "Sensor", "site": north})).await);
    let event = json!({"device": claimed, "name": "claim", "value": {"secret_hash": hex::encode(sha2::Sha256::digest(b"under-the-lid")), "for_ms": 60_000}});
    t.fact(north, "edge.event", Utc::now(), event).await;
    let attempt = async |code: &str, secret: &str| t.api(&engineer, "POST", "/devices/claim", json!({"code": code, "secret": secret})).await;
    assert!(attempt("NEW-1", "guess").await.is_err());
    assert!(attempt("NOBODY", "under-the-lid").await.is_err());
    assert!(t.api(&viewer, "POST", "/devices/claim", json!({"code": "NEW-1", "secret": "under-the-lid"})).await.is_err());
    attempt("NEW-1", "under-the-lid").await.expect("claimed");
    // It went through the gate, and the secret is in no receipt and no audit entry.
    let mut tx = t.tx().await;
    let kept: Vec<String> = sqlx::query_scalar(
        "select coalesce(result::text, '') || coalesce(input_digest, '') from logic_effect where tenant_id = $1 and capability = 'edge.device.claim_device' \
         union all select coalesce(diff::text, '') from audit_event where tenant_id = $1 and action = 'edge.claimed'",
    )
    .bind(t.tenant)
    .fetch_all(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
    assert!(kept.len() >= 2 && kept.iter().all(|k| !k.contains("under-the-lid")), "{kept:?}");
    assert_eq!(t.k.get(&t.admin, "Device", claimed, false).await.unwrap()["lifecycle"], "Claimed");
    let old = json!({"device": claimed, "name": "claim", "value": {"secret_hash": hex::encode(sha2::Sha256::digest(b"stale")), "for_ms": 1_000}});
    t.fact(north, "edge.event", Utc::now() - chrono::Duration::minutes(5), old).await;
    assert!(attempt("NEW-1", "stale").await.is_err(), "a device says for how long");

    // ───── a solution in one file ─────
    let listed = t.get(&viewer, "/solutions", json!({})).await.unwrap();
    assert_eq!(listed["solutions"].as_array().unwrap().len(), 2);
    assert!(t.api(&viewer, "POST", "/solutions/install", json!({"name": "Cold rooms"})).await.is_err());
    let done = t.api(&engineer, "POST", "/solutions/install", json!({"name": "Cold rooms"})).await.unwrap();
    assert!(done["items"].as_array().unwrap().iter().all(|i| i["added"] == true), "{done}");
    let again = t.api(&engineer, "POST", "/solutions/install", json!({"name": "Cold rooms"})).await.unwrap();
    assert!(again["items"].as_array().unwrap().iter().any(|i| i["added"] == false), "a name already taken is left alone: {again}");
    let mut tx = t.tx().await;
    let (status, live): (String, Option<bool>) =
        sqlx::query_as("select status, live from e_edge_flow where tenant_id = $1 and flow_name = 'Cold room door left open'")
            .bind(t.tenant)
            .fetch_one(&mut *tx)
            .await
            .unwrap();
    tx.commit().await.unwrap();
    assert_eq!((status.as_str(), live), ("Draft", Some(false)), "a flow from a file still goes through review");
    let out = t.get(&engineer, "/solutions/export", json!({"name": "Mine"})).await.unwrap();
    assert_eq!(out["name"], "Mine");
    assert!(out["flows"].as_array().unwrap().iter().any(|f| f["name"] == "Cold room door left open"));
    assert!(out["rules"].as_array().unwrap().iter().any(|r| r["rule_name"] == "Cold room too warm"), "{out}");
    let taken = t.api(&engineer, "POST", "/solutions/install", json!({"bundle": out})).await.unwrap();
    assert!(taken["items"].is_array(), "what comes out goes back in");

    // ───── on paper ─────
    let reports = ferrum_app_edge::reports();
    let names: Vec<String> = reports[0].catalog().iter().map(|r| r["name"].as_str().unwrap().to_string()).collect();
    assert_eq!(names, ["edge_availability", "edge_alarm_history", "edge_readings"]);
    let run_report = async |name: &str, params: &[(&str, String)]| {
        let params = params.iter().map(|(k, v)| (k.to_string(), v.clone())).collect();
        reports[0].run(&t.k, &engineer, name, &params).await
    };
    let alarms = run_report("edge_alarm_history", &[]).await.unwrap();
    assert!(alarms["rows"].is_array());
    assert!(run_report("edge_readings", &[]).await.is_err(), "it has to know which");
    assert!(run_report("nothing", &[]).await.is_err());

    // ───── as others describe a device ─────
    let twin = t.get(&viewer, &format!("/devices/{press1}/twin"), json!({})).await.unwrap();
    assert_eq!(twin["attributes"]["limit"]["desired"], 80);
    assert_eq!(twin["attributes"]["limit"]["in_step"], false, "it has been asked, and has not said so yet");
    assert_eq!(twin["operations"], json!(["fan.start", "set.limit"]));
    let td = t.get(&viewer, &format!("/devices/{press1}/td"), json!({})).await.unwrap();
    assert_eq!(td["@context"][0], "https://www.w3.org/2022/wot/td/v1.1");
    assert!(td["properties"]["limit"]["forms"].is_array(), "{td}");
    assert!(td["actions"]["fan.start"]["forms"][0]["href"].is_string());
    let shell = t.get(&viewer, &format!("/devices/{press1}/aas"), json!({})).await.unwrap();
    // The same as a repository, by the ids AAS Part 2 puts in a path.
    use base64::Engine;
    let encoded = |id: &str| base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(id);
    let by_path = t.get(&viewer, &format!("/aas/shells/{}", encoded(shell["assetAdministrationShells"][0]["id"].as_str().unwrap())), json!({})).await.unwrap();
    assert_eq!(by_path, shell["assetAdministrationShells"][0]);
    let submodel = t.get(&viewer, &format!("/aas/submodels/{}", encoded(shell["submodels"][0]["id"].as_str().unwrap())), json!({})).await.unwrap();
    assert_eq!(submodel, shell["submodels"][0]);
    let shells = t.get(&viewer, "/aas/shells", json!({})).await.unwrap();
    assert!(shells["result"].as_array().unwrap().iter().any(|s| s["id"] == by_path["id"]));

    // What a scanner saw, for whoever keeps an EPCIS repository.
    t.fact(
        north,
        "edge.event",
        Utc::now(),
        json!({"device": press1, "name": "scan", "value": {"epc": "urn:epc:id:sgtin:0614141.107346.2018", "bizStep": "shipping"}}),
    )
    .await;
    let document = t.get(&viewer, "/epcis/events", json!({})).await.unwrap();
    assert_eq!(document["type"], "EPCISDocument");
    assert_eq!(document["epcisBody"]["eventList"].as_array().unwrap().len(), 1, "only events that name an EPC: {document}");
    assert_eq!(document["epcisBody"]["eventList"][0]["bizStep"], "shipping");
    assert_eq!(shell["assetAdministrationShells"][0]["idShort"], "PRESS_1");
    assert_eq!(shell["submodels"][0]["idShort"], "OperationalData");

    // ───── how it stands ─────
    let now = Utc::now();
    telemetry::ensure_partitions(&t.k, now).await.unwrap();
    let m = Measurement {
        device_id: press1,
        metric: "temp.c".into(),
        value: 1.0,
        unit: None,
        source_time: now,
        boot: press1,
        seq: 1,
        quality: Quality::Good,
        class: Class::Sample,
    };
    let mut tx = t.tx().await;
    telemetry::ingest(&mut tx, t.tenant, north, vec![m], now).await.unwrap();
    tx.commit().await.unwrap();
    let health = t.get(&viewer, "/fleet", json!({})).await.unwrap();
    let press_row = health["definitions"].as_array().unwrap().iter().find(|d| d["name"] == "press").unwrap().clone();
    assert_eq!((press_row["devices"].as_i64(), press_row["heard"].as_i64()), (Some(2), Some(1)), "{health}");
    let site = health["sites"].as_array().unwrap().iter().find(|d| d["name"] == "North").unwrap().clone();
    assert_eq!(site["devices"], 4, "{health}");

    let today = Utc::now().date_naive().to_string();
    let hours = run_report("edge_readings", &[("device", press1.to_string()), ("metric", "temp.c".to_string()), ("from_date", today)]).await.unwrap();
    assert_eq!(hours["rows"].as_array().unwrap().iter().map(|r| r["samples"].as_i64().unwrap()).sum::<i64>(), 2, "{hours}");
    let present = run_report("edge_availability", &[("site", north.to_string())]).await.unwrap();
    let row = present["rows"].as_array().unwrap().iter().find(|r| r["device"] == "PRESS-1").unwrap().clone();
    assert!(row["minutes"].as_i64().unwrap() >= 1, "{present}");

    let seen = t.get(&viewer, &format!("/devices/{press1}/availability"), json!({"days": "1"})).await.unwrap();
    assert_eq!(seen["days"].as_array().unwrap().len(), 1, "{seen}");
    assert!(seen["percent"].as_f64().unwrap() > 0.0, "{seen}");
}

async fn press(t: &T, code: &str) -> Uuid {
    let mut tx = t.tx().await;
    let id =
        sqlx::query_scalar("select id from e_device where tenant_id = $1 and device_code = $2").bind(t.tenant).bind(code).fetch_one(&mut *tx).await.unwrap();
    tx.commit().await.unwrap();
    id
}

/// A members-only site is closed to whoever it does not list, whatever their roles: its devices are not
/// listed, counted or chosen for them, so a bulk ask neither reaches nor names them. Who may ask is the
/// ledger's to say, device by device, and a dispatcher the site lists asks as before.
#[test]
fn a_members_only_site_is_closed_to_the_fleet() {
    run(members_only());
}

/// The commands written for a device, and the speed it was asked for.
async fn written(t: &T, device: Uuid) -> (i64, Option<Value>) {
    let mut tx = t.tx().await;
    let commands: i64 = sqlx::query_scalar("select count(*) from op_command where tenant_id = $1 and target_id = $2")
        .bind(t.tenant)
        .bind(device)
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    let speed: Option<Value> = sqlx::query_scalar("select desired from edge_attribute where tenant_id = $1 and device_id = $2 and key = 'speed'")
        .bind(t.tenant)
        .bind(device)
        .fetch_optional(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    (commands, speed)
}

fn outcomes(answer: &Value) -> Vec<String> {
    let each = answer["outcomes"].as_array().unwrap().iter();
    each.map(|o| format!("{} {}", o["device"].as_str().unwrap(), o["state"].as_str().or(o["refused"].as_str()).unwrap_or_default())).collect()
}

async fn members_only() {
    let t = workspace("closed").await;
    let outsider = t.person("eng@closed.test", &["Edge Engineer", "Ops Manager"]).await;
    let engineer = t.person("only@closed.test", &["Edge Engineer"]).await;
    let listed = t.person("disp@closed.test", &["Edge Viewer", "Ops Dispatcher"]).await;
    let hall = id_of(&t.insert("Site", json!({"site_name": "Hall", "site_code": "hall"})).await);
    let members = json!([{"user_email": "disp@closed.test"}]);
    let clean = id_of(&t.insert("Site", json!({"site_name": "Clean room", "site_code": "clean", "restricted": true, "members": members})).await);
    let mut fans = Vec::new();
    for (seed, code, site) in [(1, "FAN-C", clean), (2, "FAN-H", hall)] {
        let (gw, _) = gateway(&t, &format!("GW-{code}"), site, seed).await;
        let doc = json!({"device_name": code, "device_code": code, "kind": "Machine", "site": site, "gateway": gw, "edge_tags": "fans",
            "operations": [{"operation": "fan.stop"}, {"operation": "set.speed"}]});
        let fan = id_of(&t.insert("Device", doc).await);
        for to in [Lifecycle::Claimed, Lifecycle::Provisioned, Lifecycle::Commissioned, Lifecycle::Active] {
            devices::set_lifecycle(&t.k, &t.admin, fan, to, "in service").await.unwrap();
        }
        fans.push(fan);
    }
    let (fan_c, fan_h) = (fans[0], fans[1]);

    // ───── an engineer who may dispatch, and whom the clean room does not list ─────
    let there = t.get(&outsider, "/devices", json!({"site": clean.to_string()})).await.unwrap();
    assert_eq!(codes(&there), Vec::<String>::new(), "a members-only site's devices are not listed to whoever it does not list");
    assert_eq!(codes(&t.get(&outsider, "/devices", json!({"tag": "fans"})).await.unwrap()), ["FAN-H"]);
    let health = t.get(&outsider, "/fleet", json!({})).await.unwrap();
    assert!(health["sites"].as_array().unwrap().iter().all(|s| s["name"] != "Clean room"), "nor counted: {health}");
    let none = t.api(&outsider, "POST", "/fleet/command", json!({"select": {"site": clean}, "operation": "fan.stop"})).await.unwrap();
    assert_eq!(outcomes(&none), Vec::<String>::new(), "nor chosen, nor named: {none}");
    let some = t.api(&outsider, "POST", "/fleet/command", json!({"select": {"tag": "fans"}, "operation": "fan.stop"})).await.unwrap();
    assert_eq!(outcomes(&some), ["FAN-H Queued"], "{some}");
    let set = t.api(&outsider, "POST", "/fleet/desired", json!({"select": {"ids": [fan_c, fan_h]}, "key": "speed", "value": 1})).await.unwrap();
    assert_eq!(outcomes(&set), ["FAN-H Queued"], "{set}");
    let one = t.api(&outsider, "PUT", &format!("/devices/{fan_c}/desired"), json!({"key": "speed", "value": 1})).await;
    assert!(matches!(one, Err(Error::NotFound(_))), "{one:?}");
    assert_eq!(written(&t, fan_c).await, (0, None), "nothing was written for the clean room");

    // ───── an engineer without the dispatch role: the ledger refuses each device, and nothing is kept ─────
    let asked = t.api(&engineer, "POST", "/fleet/command", json!({"select": {"tag": "fans"}, "operation": "fan.stop"})).await.unwrap();
    let set = t.api(&engineer, "POST", "/fleet/desired", json!({"select": {"tag": "fans"}, "key": "speed", "value": 3})).await.unwrap();
    for refused in [&asked, &set] {
        let each = refused["outcomes"].as_array().unwrap();
        assert!(each.len() == 1 && each[0]["device"] == "FAN-H" && each[0]["refused"].as_str().is_some_and(|w| w.contains("Ops Dispatcher")), "{refused}");
    }
    let one = t.api(&engineer, "PUT", &format!("/devices/{fan_h}/desired"), json!({"key": "speed", "value": 3})).await;
    assert!(matches!(one, Err(Error::Forbidden(_))), "{one:?}");
    assert_eq!(written(&t, fan_h).await, (2, Some(json!(1))), "what the ledger refused wrote no command and changed no setting");

    // ───── a dispatcher the clean room lists asks as before ─────
    assert_eq!(codes(&t.get(&listed, "/devices", json!({"site": clean.to_string()})).await.unwrap()), ["FAN-C"]);
    let asked = t
        .api(&listed, "POST", "/fleet/command", json!({"select": {"site": clean}, "operation": "fan.stop"}))
        .await
        .expect("a dispatcher the site lists asks its devices");
    assert_eq!(outcomes(&asked), ["FAN-C Queued"], "{asked}");
    let one = t.api(&listed, "PUT", &format!("/devices/{fan_c}/desired"), json!({"key": "speed", "value": 2})).await.expect("and asks one for a setting");
    assert_eq!(one["state"], "Queued", "{one}");
    assert_eq!(written(&t, fan_c).await, (2, Some(json!(2))));

    // ───── an administrator sees every site, and asks only with the dispatch role ─────
    let refused = t.api(&t.admin, "POST", "/fleet/command", json!({"select": {"ids": [fan_c]}, "operation": "fan.stop"})).await.unwrap();
    assert!(refused["outcomes"][0]["refused"].as_str().is_some_and(|w| w.contains("Ops Dispatcher")), "{refused}");
    t.k.set_user_roles(&t.admin, t.admin.user, &["Ops Dispatcher".to_string()]).await.unwrap();
    let dispatcher = t.k.load_ctx(t.tenant, t.admin.user, None, "it".into()).await.unwrap();
    let asked = t.api(&dispatcher, "POST", "/fleet/command", json!({"select": {"ids": [fan_c]}, "operation": "fan.stop"})).await.unwrap();
    assert_eq!(outcomes(&asked), ["FAN-C Queued"], "and does, given it: {asked}");
}

/// Nothing IoT Edge reads of a members-only site reaches whoever it does not list: no row, no count and
/// no name, in a list, on a dashboard or in a report, and a device or an alarm of it asked for by id is
/// not there. Whoever it lists, and an administrator, see it as before; a device of no site is everyone's.
#[test]
fn a_members_only_site_shows_nothing_of_itself() {
    run(nothing_of_it());
}

/// What a person reads of the fleet, by where they read it, as text.
async fn everything(t: &T, who: &Ctx, rollout: Uuid, flow: Uuid, hall_fan: Uuid, board: &Value) -> Vec<(String, String)> {
    let mut seen = Vec::new();
    let paths = ["/overview", "/alarms", "/charging", "/robots", "/epcis/events"].map(str::to_string);
    for path in paths.into_iter().chain([format!("/rollouts/{rollout}"), format!("/flows/{flow}/traces"), format!("/devices/{hall_fan}")]) {
        let answer = t.get(who, &path, json!({"all": "1"})).await.unwrap();
        seen.push((path, answer));
    }
    seen.push(("/boards/data".into(), t.api(who, "POST", "/boards/data", json!({"body": board.to_string()})).await.unwrap()));
    let reports = ferrum_app_edge::reports();
    for name in ["edge_availability", "edge_alarm_history"] {
        seen.push((name.into(), reports[0].run(&t.k, who, name, &std::collections::HashMap::new()).await.unwrap()));
    }
    seen.into_iter().map(|(at, answer)| (at, answer.to_string().to_lowercase())).collect()
}

async fn nothing_of_it() {
    let t = workspace("hidden").await;
    let outsider = t.person("eng@hidden.test", &["Edge Engineer"]).await;
    let member = t.person("member@hidden.test", &["Edge Engineer"]).await;
    let hall = id_of(&t.insert("Site", json!({"site_name": "Hall", "site_code": "hall"})).await);
    let members = json!([{"user_email": "member@hidden.test"}]);
    let clean = id_of(&t.insert("Site", json!({"site_name": "Clean room", "site_code": "clean", "restricted": true, "members": members})).await);
    let rule = json!({"rule_name": "Too hot", "metric": "temp.c", "comparison": "Above", "limit_value": 80, "severity": "Warning"});
    let rule = id_of(&t.insert("EdgeRule", rule).await);
    // No reading is kept here: telemetry remembers, for the whole test binary, the day it last made partitions
    // for, so a second scenario in this binary keeping readings on a database reset since would find none.
    let now = Utc::now();
    let mut fans = Vec::new();
    for (seed, place, site) in [(1, "CLEAN", clean), (2, "HALL", hall)] {
        let (gw, _) = gateway(&t, &format!("{place}-GW"), site, seed).await;
        let doc = json!({"device_name": format!("{place} fan"), "device_code": format!("{place}-FAN"), "kind": "Machine", "site": site, "gateway": gw,
            "operations": [{"operation": "fan.stop"}]});
        let fan = id_of(&t.insert("Device", doc).await);
        for to in [Lifecycle::Claimed, Lifecycle::Provisioned, Lifecycle::Commissioned, Lifecycle::Active] {
            devices::set_lifecycle(&t.k, &t.admin, fan, to, "in service").await.unwrap();
        }
        t.insert("Device", json!({"device_name": format!("{place} robot"), "device_code": format!("{place}-AMR"), "kind": "Robot", "site": site})).await;
        // An unknown device its gateway heard, a scan and an alarm.
        let mut tx = t.tx().await;
        let stranger = format!("{place}-STRANGER");
        sqlx::query("insert into edge_stranger (tenant_id, gateway_id, code) values ($1, $2, $3)")
            .bind(t.tenant)
            .bind(gw)
            .bind(stranger)
            .execute(&mut *tx)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        t.fact(site, "edge.event", now, json!({"device": fan, "name": "scan", "value": {"epc": format!("urn:epc:{place}:1")}})).await;
        t.fact(site, "edge.alarm", now, json!({"rule": rule, "device": fan, "raised": true, "value": 91.0})).await;
        fans.push(fan);
    }
    let (clean_fan, hall_fan) = (fans[0], fans[1]);
    t.insert("Device", json!({"device_name": "Loose", "device_code": "LOOSE-1", "kind": "Sensor"})).await;
    t.insert("EdgeRelation", json!({"from_device": hall_fan, "relation": "Feeds", "to_device": clean_fan})).await;
    t.insert("Device", json!({"device_name": "Charger", "device_code": "CLEAN-CP", "kind": "Machine", "site": clean})).await;
    let start = json!({"connectorId": 1, "idTag": "A", "meterStart": 10, "timestamp": now});
    t.fact(clean, "edge.transaction", now, json!({"code": "CLEAN-CP", "call": "1", "action": "StartTransaction", "transaction": 7, "said": start})).await;
    // A rollout's devices and a flow's traces, as they are kept.
    let (rollout, flow) = (Uuid::now_v7(), Uuid::now_v7());
    let mut tx = t.tx().await;
    for (fan, code) in [(clean_fan, "CLEAN-FAN"), (hall_fan, "HALL-FAN")] {
        sqlx::query("insert into edge_rollout_device (tenant_id, rollout_id, device_id) values ($1, $2, $3)")
            .bind(t.tenant)
            .bind(rollout)
            .bind(fan)
            .execute(&mut *tx)
            .await
            .unwrap();
        sqlx::query("insert into edge_flow_trace (tenant_id, id, flow_id, node, device, at) values ($1, $2, $3, 'in', $4, now())")
            .bind(t.tenant)
            .bind(Uuid::now_v7())
            .bind(flow)
            .bind(code)
            .execute(&mut *tx)
            .await
            .unwrap();
    }
    let clean_alarm: Uuid = sqlx::query_scalar("select id from e_edge_alarm where tenant_id = $1 and device = $2")
        .bind(t.tenant)
        .bind(clean_fan)
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let board = json!({"widgets": [
        {"id": "table", "type": "table"}, {"id": "alarms", "type": "alarms"}, {"id": "map", "type": "map"},
        {"id": "value", "type": "value", "device": clean_fan}, {"id": "events", "type": "events", "device": clean_fan},
        {"id": "line", "type": "line", "sources": [{"device": clean_fan, "metric": "temp.c"}]}]});

    // ───── whoever the clean room does not list: no row, no count, no name ─────
    let seen = everything(&t, &outsider, rollout, flow, hall_fan, &board).await;
    for (at, text) in &seen {
        assert!(!text.contains("clean"), "{at} shows the clean room to whoever it does not list: {text}");
    }
    let overview = t.get(&outsider, "/overview", json!({})).await.unwrap();
    assert_eq!((overview["devices"].as_i64(), &overview["alarms"]), (Some(2), &json!({"Warning": 1})), "nor counts it: {overview}");
    assert_eq!(t.get(&outsider, "/epcis/events", json!({})).await.unwrap()["epcisBody"]["eventList"].as_array().map(Vec::len), Some(1));
    let shown = t.api(&outsider, "POST", "/boards/data", json!({"body": board.to_string()})).await.unwrap();
    assert!(["value", "events", "line"].iter().all(|w| shown[w]["error"].is_string()), "a widget on its device answers that it is not there: {shown}");
    assert!(seen.iter().any(|(at, text)| at == "edge_availability" && text.contains("loose-1")), "a device of no site is everyone's");
    let device = |path: &str| format!("/devices/{clean_fan}{path}");
    let by_id = ["", "/twin", "/td", "/aas", "/availability", "/history", "/connection"].map(device);
    for path in by_id.iter().cloned().chain([format!("/alarms/{clean_alarm}")]) {
        let got = t.get(&outsider, &path, json!({"metrics": "temp.c"})).await;
        assert!(matches!(got, Err(Error::NotFound(_))), "{path} answers for a site closed to whoever asks: {got:?}");
    }
    let acts = [
        ("PUT", device("/desired"), json!({"key": "speed", "value": 1})),
        ("POST", format!("/alarms/{clean_alarm}/acknowledge"), json!({})),
        ("POST", format!("/alarms/{clean_alarm}/clear"), json!({"note": "gone"})),
        ("POST", format!("/alarms/{clean_alarm}/assign"), json!({"user": outsider.user})),
        ("POST", format!("/alarms/{clean_alarm}/shelve"), json!({"minutes": 5})),
        ("POST", format!("/alarms/{clean_alarm}/note"), json!({"text": "seen"})),
    ];
    for (method, path, body) in acts {
        let got = t.api(&outsider, method, &path, body).await;
        assert!(matches!(got, Err(Error::NotFound(_))), "{method} {path} acts on a site closed to whoever asks: {got:?}");
    }

    // ───── whoever it lists, and an administrator, see it as before ─────
    for (at, text) in everything(&t, &member, rollout, flow, hall_fan, &board).await {
        assert!(text.contains("clean"), "{at} shows the clean room to whoever it lists: {text}");
    }
    for path in &by_id {
        t.get(&member, path, json!({"metrics": "temp.c"})).await.unwrap_or_else(|e| panic!("{path}: {e:?}"));
    }
    let alarm = t.get(&member, &format!("/alarms/{clean_alarm}"), json!({})).await.unwrap();
    assert_eq!((&alarm["status"], &alarm["notes"]), (&json!("Active"), &json!([])), "and nothing the outsider tried was done: {alarm}");
    let overview = t.get(&t.admin, "/overview", json!({})).await.unwrap();
    assert_eq!((overview["devices"].as_i64(), &overview["alarms"]), (Some(4), &json!({"Warning": 2})), "{overview}");
}

// ───── asking many devices is one declared operation, and each asking leaves a request ─────

/// A hall with two fans in service and one not, a clean room (members only) with one fan, a dispatcher the clean room
/// does not list, an engineer without the dispatch role, and someone with no Edge role.
struct Hall {
    t: T,
    dispatcher: Ctx,
    engineer: Ctx,
    nobody: Ctx,
    fans: Vec<Uuid>,
}

async fn hall(slug: &str) -> Hall {
    let t = workspace(slug).await;
    let dispatcher = t.person(&format!("disp@{slug}.test"), &["Edge Viewer", "Ops Dispatcher"]).await;
    let engineer = t.person(&format!("eng@{slug}.test"), &["Edge Engineer"]).await;
    let nobody = t.person(&format!("nobody@{slug}.test"), &[]).await;
    let hall = id_of(&t.insert("Site", json!({"site_name": "Hall", "site_code": "hall"})).await);
    let members = json!([{"user_email": format!("someone@{slug}.test")}]);
    let clean = id_of(&t.insert("Site", json!({"site_name": "Clean room", "site_code": "clean", "restricted": true, "members": members})).await);
    let mut fans = Vec::new();
    for (seed, code, site, in_service) in [(1, "FAN-H1", hall, true), (2, "FAN-H2", hall, true), (3, "FAN-H3", hall, false), (4, "FAN-C", clean, true)] {
        let (gw, _) = gateway(&t, &format!("GW-{code}"), site, seed).await;
        let doc = json!({"device_name": code, "device_code": code, "kind": "Machine", "site": site, "gateway": gw, "edge_tags": "fans",
            "operations": [{"operation": "fan.stop"}, {"operation": "set.speed"}]});
        let fan = id_of(&t.insert("Device", doc).await);
        let path =
            if in_service { vec![Lifecycle::Claimed, Lifecycle::Provisioned, Lifecycle::Commissioned, Lifecycle::Active] } else { vec![Lifecycle::Claimed] };
        for to in path {
            devices::set_lifecycle(&t.k, &t.admin, fan, to, "set up").await.unwrap();
        }
        fans.push(fan);
    }
    Hall { t, dispatcher, engineer, nobody, fans }
}

/// A site request carrying an `Idempotency-Key`.
async fn keyed(t: &T, who: &Ctx, path: &str, body: Value, key: &str) -> Result<Value, Error> {
    let site = t.k.hooks.site("edge").unwrap().clone();
    let mut headers = serde_json::Map::new();
    headers.insert("idempotency-key".into(), json!(key));
    site.handle(&t.k, request(t, Some(who), "POST", path, headers, body.to_string().into_bytes()))
        .await
        .map(|r| serde_json::from_slice(&r.body).unwrap_or(Value::Null))
}

async fn count(t: &T, sql: &str) -> i64 {
    let mut tx = t.tx().await;
    let n: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(sql.to_string())).bind(t.tenant).fetch_one(&mut *tx).await.unwrap();
    tx.commit().await.unwrap();
    n
}

const BULK_COMMANDS: &str = "select count(*) from op_command where tenant_id = $1 and workflow_id like 'bulk:%'";
const REQUESTS: &str = "select count(*) from e_edge_fleet_request where tenant_id = $1";

#[test]
fn asking_the_fleet_leaves_one_request_with_every_outcome() {
    run(async {
        let h = hall("fleetreq").await;
        let t = &h.t;
        let answer = t.api(&h.dispatcher, "POST", "/fleet/command", json!({"select": {"tag": "fans"}, "operation": "fan.stop"})).await.unwrap();
        let each = answer["outcomes"].as_array().unwrap();
        assert_eq!(each.len(), 3, "the clean room's fan is not chosen, nor named: {answer}");
        assert_eq!(each.iter().filter(|o| o["command"].is_string()).count(), 2, "{answer}");
        assert_eq!(each.iter().filter(|o| o["refused"].is_string()).count(), 1, "the one not in service says why: {answer}");
        assert!(each.iter().all(|o| o["device"] != "FAN-C"), "{answer}");
        let request = answer["request"].as_str().expect("the request is named in the answer").to_string();
        assert_eq!(count(t, REQUESTS).await, 1);
        let mut tx = t.tx().await;
        let row: (String, i64, i64, Value) =
            sqlx::query_as("select kind, asked, refused, outcomes from e_edge_fleet_request where tenant_id = $1 and id = $2::uuid")
                .bind(t.tenant)
                .bind(&request)
                .fetch_one(&mut *tx)
                .await
                .unwrap();
        tx.commit().await.unwrap();
        assert_eq!((row.0.as_str(), row.1, row.2), ("Command", 2, 1));
        assert_eq!(row.3, answer["outcomes"], "what each answered is kept as it was said");
    });
}

#[test]
fn the_same_key_asks_each_device_once() {
    run(async {
        let h = hall("fleetkey").await;
        let t = &h.t;
        let body = json!({"select": {"tag": "fans"}, "operation": "fan.stop"});
        let first = keyed(t, &h.dispatcher, "/fleet/command", body.clone(), "one-asking-1").await.unwrap();
        let again = keyed(t, &h.dispatcher, "/fleet/command", body.clone(), "one-asking-1").await.unwrap();
        assert_eq!(again["request"], first["request"], "the same key is the same asking");
        assert_eq!(count(t, BULK_COMMANDS).await, 2, "two devices were asked, once");
        assert_eq!(count(t, REQUESTS).await, 1);
        // A first try that failed after some devices were asked is made again under the same key: the ledger returns
        // each first command instead of a second.
        let b = json!({"select": {"tag": "fans"}, "operation": "fan.stop"});
        let one = ferrum_app_edge::fleet::command(&t.k, &h.dispatcher, &b, "k1").await.unwrap();
        let two = ferrum_app_edge::fleet::command(&t.k, &h.dispatcher, &b, "k1").await.unwrap();
        let ids = |a: &Value| a["outcomes"].as_array().unwrap().iter().filter_map(|o| o["command"].as_str().map(str::to_string)).collect::<Vec<_>>();
        assert_eq!(ids(&one), ids(&two), "the same commands, not new ones");
        assert_eq!(count(t, BULK_COMMANDS).await, 4, "2 from the first key and 2 from k1, not 6");
    });
}

#[test]
fn a_setting_for_many_is_one_request() {
    run(async {
        let h = hall("fleetset").await;
        let t = &h.t;
        let answer = t.api(&h.dispatcher, "POST", "/fleet/desired", json!({"select": {"tag": "fans"}, "key": "speed", "value": 40})).await.unwrap();
        assert_eq!(answer["outcomes"].as_array().unwrap().len(), 3, "{answer}");
        for fan in [h.fans[0], h.fans[1]] {
            assert_eq!(written(t, fan).await.1, Some(json!(40)), "a setting wanted on each fan in service");
        }
        assert_eq!(written(t, h.fans[2]).await.1, None, "and not on the one the ledger refused");
        assert_eq!(written(t, h.fans[3]).await.1, None, "nor on the clean room's");
        assert_eq!(count(t, REQUESTS).await, 1);
        let mut tx = t.tx().await;
        let row: (String, Option<String>, Option<String>) =
            sqlx::query_as("select kind, setting, operation from e_edge_fleet_request where tenant_id = $1").bind(t.tenant).fetch_one(&mut *tx).await.unwrap();
        tx.commit().await.unwrap();
        assert_eq!((row.0.as_str(), row.1.as_deref(), row.2), ("Setting", Some("speed"), None));
    });
}

#[test]
fn a_fleet_request_cannot_be_made_or_changed_by_hand() {
    run(async {
        let h = hall("fleethand").await;
        let t = &h.t;
        let made = t.k.insert(&h.engineer, "EdgeFleetRequest", obj(json!({}))).await;
        assert!(format!("{made:?}").contains("made by asking"), "{made:?}");
        t.api(&h.dispatcher, "POST", "/fleet/command", json!({"select": {"tag": "fans"}, "operation": "fan.stop"})).await.unwrap();
        let mut tx = t.tx().await;
        let id: Uuid = sqlx::query_scalar("select id from e_edge_fleet_request where tenant_id = $1").bind(t.tenant).fetch_one(&mut *tx).await.unwrap();
        tx.commit().await.unwrap();
        let changed = t.k.update(&h.engineer, "EdgeFleetRequest", id, obj(json!({"summary": "changed"})), None).await;
        assert!(matches!(changed, Err(Error::Forbidden(_))), "a request is not changed: {changed:?}");
    });
}

#[test]
fn a_person_without_an_edge_role_cannot_ask() {
    run(async {
        let h = hall("fleetnone").await;
        let t = &h.t;
        let refused = t.api(&h.nobody, "POST", "/fleet/command", json!({"select": {"tag": "fans"}, "operation": "fan.stop"})).await;
        assert!(refused.is_err(), "{refused:?}");
        let refused = t.api(&h.nobody, "POST", "/fleet/desired", json!({"select": {"tag": "fans"}, "key": "speed", "value": 1})).await;
        assert!(refused.is_err(), "{refused:?}");
        assert_eq!(count(t, BULK_COMMANDS).await, 0, "no command was written");
        assert_eq!(count(t, REQUESTS).await, 0, "and no request");
    });
}
