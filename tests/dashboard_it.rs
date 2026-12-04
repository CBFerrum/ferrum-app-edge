//! The "IoT Edge overview" dashboard: its tiles ask Edge's own operations, so what a person sees of it is what the
//! overview shows them (a site closed to them is left out), and the dashboard is shared with Edge's roles only.

mod support;

use chrono::{Duration, Utc};
use ferrum_kernel::Error;
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use support::*;
use uuid::Uuid;

/// A figure a widget carries: a number, or its text.
fn number(v: &Value) -> i64 {
    v.as_i64().or_else(|| v.as_str().and_then(|s| s.parse().ok())).unwrap_or_else(|| panic!("a figure, not {v}"))
}

async fn alarm(t: &T, device: Uuid, severity: &str, status: &str, days_ago: i64) {
    let doc = json!({"summary": format!("{severity} {status}"), "device": device, "severity": severity, "status": status,
        "raised_at": (Utc::now() - Duration::days(days_ago)).to_rfc3339()});
    t.k.insert(&ferrum_domain::util::elevated(&t.admin), "EdgeAlarm", obj(doc)).await.unwrap_or_else(|e| panic!("alarm: {e:?}"));
}

async fn active_device(t: &T, code: &str, site: Uuid, seed: u8) -> Uuid {
    let (gw, _) = gateway(t, &format!("GW-{code}"), site, seed).await;
    let doc = json!({"device_name": code, "device_code": code, "kind": "Machine", "site": site, "gateway": gw, "operations": [{"operation": "fan.stop"}]});
    let device = id_of(&t.insert("Device", doc).await);
    for to in [
        ferrum_ops::contract::Lifecycle::Claimed,
        ferrum_ops::contract::Lifecycle::Provisioned,
        ferrum_ops::contract::Lifecycle::Commissioned,
        ferrum_ops::contract::Lifecycle::Active,
    ] {
        ferrum_ops::devices::set_lifecycle(&t.k, &t.admin, device, to, "in service").await.unwrap();
    }
    device
}

#[test]
fn edge_items_install_and_show_with_a_viewers_rights() {
    run(async {
        let t = workspace_with_studio("overview").await;
        let k = t.k.clone();
        let viewer = t.person("view@overview.test", &["Edge Viewer", "Studio User"]).await;
        let member = t.person("member@overview.test", &["Edge Viewer", "Studio User"]).await;
        let none = t.person("none@overview.test", &["Studio User"]).await;
        let hall = id_of(&t.insert("Site", json!({"site_name": "Hall", "site_code": "hall"})).await);
        let members = json!([{"user_email": "member@overview.test"}]);
        let clean = id_of(&t.insert("Site", json!({"site_name": "Clean room", "site_code": "clean", "restricted": true, "members": members})).await);
        let hall_fan = active_device(&t, "HALL-FAN", hall, 1).await;
        let clean_fan = active_device(&t, "CLEAN-FAN", clean, 2).await;
        // The hall: a critical and a warning that are open, and one cleared; the clean room: a critical that is open.
        alarm(&t, hall_fan, "Critical", "Active", 0).await;
        alarm(&t, hall_fan, "Warning", "Active", 0).await;
        alarm(&t, hall_fan, "Warning", "Cleared", 0).await;
        alarm(&t, clean_fan, "Critical", "Active", 0).await;

        let listed = ferrum_studio::builder::list(&k, &t.admin, "Dashboard", None, None, Some("edge")).await.unwrap();
        let rows = listed["rows"].as_array().unwrap();
        let named = |r: &&Value| r["label"] == "IoT Edge overview" || r["name"] == "IoT Edge overview";
        let row = rows.iter().find(named).unwrap_or_else(|| panic!("the package's dashboard is listed: {listed}"));
        assert_eq!(row["is_standard"], json!(true), "a standard item: {row}");
        let board: Uuid = row["id"].as_str().unwrap().parse().unwrap();

        let read = |who: &ferrum_kernel::Ctx| {
            let (k, who) = (k.clone(), who.clone());
            async move {
                let r = ferrum_studio::builder::dashboard_read(&k, &who, board, &Map::new(), true).await?;
                Ok::<_, Error>(
                    r["items"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|i| (i["i"].as_str().unwrap().to_string(), i["widget"].clone()))
                        .collect::<HashMap<String, Value>>(),
                )
            }
        };
        let last = |w: &Value| number(&w["points"].as_array().unwrap().last().unwrap()["value"]);

        // Someone the clean room does not list sees the hall only.
        let seen = read(&viewer).await.expect("a viewer opens it");
        assert_eq!(number(&seen["alarms"]["value"]), 2, "{seen:?}");
        assert_eq!(number(&seen["critical"]["value"]), 1);
        assert_eq!(seen["raised"]["points"].as_array().unwrap().len(), 14, "every day of the range, with or without alarms");
        assert_eq!(last(&seen["raised"]), 3, "today's, the cleared one raised too");
        let overview = t.get(&viewer, "/overview", json!({})).await.unwrap();
        assert_eq!(number(&seen["devices"]["value"]), number(&overview["devices"]), "the overview's own count of devices");

        // The member sees the clean room as well.
        let seen = read(&member).await.expect("a member opens it");
        assert_eq!(number(&seen["alarms"]["value"]), 3);
        assert_eq!(number(&seen["critical"]["value"]), 2);
        assert_eq!(last(&seen["raised"]), 4);

        // Not shared with someone who holds none of Edge's roles: its existence is not told.
        let e = ferrum_studio::builder::dashboard_read(&k, &none, board, &Map::new(), false).await.expect_err("not shared");
        assert_eq!(e.code(), "not_found");
    });
}

#[test]
fn a_fleet_figure_is_the_overviews() {
    run(async {
        let t = workspace_with_studio("figure").await;
        let viewer = t.person("view@figure.test", &["Edge Viewer"]).await;
        let hall = id_of(&t.insert("Site", json!({"site_name": "Hall", "site_code": "hall"})).await);
        let clean = id_of(
            &t.insert(
                "Site",
                json!({"site_name": "Clean room", "site_code": "clean", "restricted": true, "members": json!([{"user_email": "other@figure.test"}])}),
            )
            .await,
        );
        let hall_fan = active_device(&t, "HALL-FAN", hall, 1).await;
        let clean_fan = active_device(&t, "CLEAN-FAN", clean, 2).await;
        alarm(&t, hall_fan, "Critical", "Active", 0).await;
        alarm(&t, hall_fan, "Warning", "Active", 0).await;
        alarm(&t, clean_fan, "Critical", "Active", 0).await;
        let call = |what: &str, key: &str| {
            ferrum_kernel::capability::Invocation::new("edge.edge_dashboard.figure", json!({"params": {"what": what}})).key(key.to_string())
        };
        let got = t.k.invoke(&viewer, call("alarms", "fig-1")).await.unwrap();
        assert_eq!(got.result, json!({"value": 2}), "the clean room's alarm is not counted");
        let got = t.k.invoke(&viewer, call("nonsense", "fig-2")).await;
        assert!(format!("{got:?}").contains("what"), "a word that is none of the figures names its parameter: {got:?}");
    });
}
