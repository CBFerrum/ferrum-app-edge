//! HTTP endpoints.
//!
//! Under `/api/app/edge/`, for signed-in people:
//!
//! | Method & path | Who | What |
//! |---|---|---|
//! | `GET /overview` | Edge Viewer | gateways with their connections, what is alarmed, strangers |
//! | `GET /templates` | Edge Viewer | definitions to start from |
//! | `POST /definitions/try` | Edge Engineer | `{body, topic?, sample?, sample_hex?}`: checks a definition and reads a sample |
//! | `POST /flows/try` | Edge Engineer or Reviewer | `{body, script?, until?}`: checks a flow and walks a script through it |
//! | `GET /devices` | Edge Viewer | `?q=&site=&definition=&tag=&asset=`: what the gateways reach, on the sites open to whoever asks |
//! | `POST /devices/claim` | Edge Engineer | `{code, secret}`: shows a person holds a device |
//! | `GET /solutions` | Edge Viewer | what comes with this app |
//! | `POST /solutions/install` | Edge Engineer | `{name}` or `{bundle}`, as drafts |
//! | `GET /solutions/export` | Edge Engineer | what is here, as a bundle, with nothing secret in it |
//! | `GET /rollouts/{id}` | Edge Viewer | how a rollout of firmware stands, device by device |
//! | `GET /charging` | Edge Viewer | `?device=`: charging sessions, newest first |
//! | `POST /charging/{id}/settle` | Edge Engineer or Ops Manager | `{reference, energy_wh?, note?}`: a stopped session becomes money |
//! | `GET /fleet` | Edge Viewer | how each definition and site stands, and the versions running, of the sites open to whoever asks |
//! | `GET /devices/{id}/twin` | Edge Viewer | what was asked of it and what it reports |
//! | `GET /devices/{id}/td` | Edge Viewer | a W3C Thing Description |
//! | `GET /devices/{id}/aas` | Edge Viewer | an Asset Administration Shell |
//! | `GET /devices/{id}/availability` | Edge Viewer | `?days=`: how much of each day it was heard |
//! | `POST /devices/import` | Edge Engineer | `{csv, tokens?}`: many devices, each row on its own |
//! | `POST /fleet/command` | Edge Viewer | `{select, operation, payload, expires_in_secs?}`: one command each, through the ledger, which asks each for the dispatch role and an open site; the operation `ask_command` of an Edge Fleet Request |
//! | `POST /fleet/desired` | Edge Viewer | `{select, key, value}`: the same for a setting (`ask_setting`) |
//! | `GET /flows/{id}/versions` | Edge Viewer | every version that ran, newest first |
//! | `GET /flows/{id}/traces` | Edge Viewer | `?since=`: what passed through a flow being watched |
//! | `POST /flows/{id}/simulate` | Edge Engineer | `{script, until?}`: the same for what is saved, which is what lets it go for review |
//! | `GET /devices` | Edge Viewer | `?q=`: what is reached, by what and from where |
//! | `GET /devices/{id}` | Edge Viewer | attributes, newest values, open alarms, recent events |
//! | `GET /devices/{id}/history` | Edge Viewer | `?metrics=a,b&from=&to=&points=`: samples for a short period, rollups for a long one |
//! | `POST /boards/data` | Edge Viewer | `{body, vars?, last_secs?}`: what each widget of a dashboard shows |
//! | `POST /boards/{id}/share` | Edge Engineer | a link for anyone, shown once, replacing the one before |
//! | `DELETE /boards/{id}/share` | Edge Engineer | no link any more |
//! | `GET /alarms` | Edge Viewer | `?all=1` for those cleared too: newest first |
//! | `PUT /devices/{id}/desired` | Edge Viewer | `{key, value}`: asks for an attribute through the ledger, which asks for the dispatch role and an open site |
//! | `POST /devices/{id}/token` | Edge Engineer | a token for a device that talks to us directly, shown once |
//! | `GET /devices/{id}/connection` | Edge Viewer | how it connects: addresses and which proofs it has, and no secrets |
//! | `POST /devices/{id}/credentials` | Edge Engineer | `{kind: token}`, `{kind: password, client_id?, username?}` or `{kind: certificate, certificate}`: a secret is shown once |
//! | `DELETE /devices/{id}/credentials` | Edge Engineer | `?kind=`: one way of proving who it is, or all of them |
//! | `POST /definitions/{id}/provisioning` | Edge Engineer | a key and secret with which devices of this definition add themselves; the secret is shown once |
//! | `DELETE /definitions/{id}/provisioning` | Edge Engineer | no more of that |
//! | `POST /strangers/claim` | Edge Engineer | `{gateway, code, name?, definition?}`: a device heard on a shared connection becomes a record |
//! | `POST /alarms/{id}/acknowledge` | Edge Engineer | `{note?}` |
//! | `GET /alarms/{id}` | Edge Viewer | an alarm, its timeline and who was told |
//! | `POST /alarms/{id}/clear` | Edge Engineer | `{note}`: closes it by hand, saying why |
//! | `POST /alarms/{id}/assign` | Edge Engineer | `{user}`, or null |
//! | `POST /alarms/{id}/shelve` | Edge Engineer | `{minutes}`: tells nobody for a while, and zero ends that |
//! | `POST /alarms/{id}/note` | Edge Engineer | `{text}` |
//! | `GET /robots` | Edge Viewer | robots, where each is and what it is doing |
//!
//! Under `/api/site/{tenant}/edge/`:
//!
//! | Method & path | Who | What |
//! |---|---|---|
//! | `POST /config` | a gateway, signed | [`ConfigRequest`]: what it should be, if that changed |
//! | `POST /ingest` | a device, by token | `{values, state?, attributes?, at?}` |
//! | `GET /aas/shells`, `/aas/shells/{id}`, `/aas/submodels/{id}` | Edge Viewer | AAS Part 2's repository, reading only |
//! | `GET /epcis/events?from=&to=` | Edge Viewer | What scanners saw, as a GS1 EPCIS 2.0 document |
//! | `GET /shared/{token}` | anyone with the link | what a shared dashboard shows, and nothing it does not |

use crate::{config, fleet};
use async_trait::async_trait;
use base64::Engine;
use chrono::{DateTime, Utc};
use ferrum_domain::util::sys;
use ferrum_edge_contract::driver;
use ferrum_edge_contract::edge::{ConfigRequest, ConfigResponse};
use ferrum_edge_contract::flow;
use ferrum_kernel::capability::{Invocation, PRODUCTION};
use ferrum_kernel::{Ctx, Doc, Error, Kernel, Result, Site, SiteRequest, SiteResponse, audit};
use ferrum_ops::commands::{self, Issuer, NewCommand};
use ferrum_ops::contract::telemetry::{Class, Quality};
use ferrum_ops::contract::{Fact, Measurement};
use ferrum_ops::identity::{self, Refused};
use ferrum_ops::telemetry;
use rand::RngCore;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use uuid::Uuid;

pub struct EdgeSite;

pub(crate) const READ: &[&str] = &["Edge Viewer", "Edge Engineer", "Edge Reviewer"];
pub(crate) const ENGINEER: &[&str] = &["Edge Engineer"];
pub(crate) const FLOWS: &[&str] = &["Edge Engineer", "Edge Reviewer"];
/// Making a charging session money. Asking equipment for anything takes no list here: the ledger asks
/// whoever asks, device by device, for the dispatch role and a site that admits them.
const SETTLE: &[&str] = &["Edge Engineer", "Ops Manager"];

/// What a device sends in one call, at most.
const MAX_INGEST: usize = 256 << 10;

/// The rule Operations keeps (its own is not public): an administrator reads and configures without the
/// role, and settles only with it, which they can give themselves. `has_role` holds every role for an
/// administrator, so the roles held are read here instead.
pub(crate) fn may(ctx: &Ctx, roles: &[&str]) -> Result<()> {
    let admin = ctx.is_admin && [READ, ENGINEER, FLOWS].contains(&roles);
    if admin || roles.iter().any(|r| ctx.roles.iter().any(|held| held == r)) {
        return Ok(());
    }
    Err(Error::Forbidden(format!("this takes one of: {}", roles.join(", "))))
}

/// A screen's change goes through the same declared operation an agent or a program calls, as the person, under
/// the request's Idempotency-Key, or a key made for this one request.
async fn through(k: &Kernel, ctx: &Ctx, req: &SiteRequest, capability: &str, id: impl Into<Option<Uuid>>, params: Value) -> Result<Value> {
    // Built field by field: the parity check resolves calls by name, and this crate's gateway has many a `new`.
    // A Value answers Null for a header that is not there (a Map would panic).
    let key = match &Value::Object(req.headers.clone())["idempotency-key"] {
        Value::String(key) if (8..=200).contains(&key.len()) => key.clone(),
        Value::Null => Uuid::now_v7().to_string(),
        _ => return Err(Error::invalid("send an Idempotency-Key of 8 to 200 characters")),
    };
    // A collection operation names no record.
    let input = match id.into() {
        Some(id) => json!({"id": id, "params": params}),
        None => json!({"params": params}),
    };
    let inv = Invocation { capability: capability.into(), version: None, input, effect_key: Some(key), environment: PRODUCTION.into() };
    Ok(k.invoke(ctx, inv).await?.result)
}

/// A parameter that is any JSON value is given as its text (the platform's parameters are one plain value each): the
/// route turns a value into text with this, and an empty or missing one is left out.
pub(crate) fn as_text(v: &Value) -> Value {
    if v.is_null() { Value::Null } else { Value::String(v.to_string()) }
}

/// What [`as_text`] made, read back. Missing is null.
pub(crate) fn json_param(params: &Value, name: &str) -> Result<Value> {
    match params[name].as_str().map(str::trim).filter(|t| !t.is_empty()) {
        None => Ok(Value::Null),
        Some(text) => serde_json::from_str(text).map_err(|e| Error::field(name, format!("it is not JSON: {e}"))),
    }
}

/// Parameters without the ones left out, for a route that passes what it was given.
pub(crate) fn given(items: Vec<(&str, Value)>) -> Value {
    Value::Object(items.into_iter().filter(|(_, v)| !v.is_null()).map(|(k, v)| (k.to_string(), v)).collect())
}

fn ok(v: Value) -> SiteResponse {
    SiteResponse::json(200, &v)
}

fn body(req: &SiteRequest) -> Result<Value> {
    serde_json::from_slice(&req.body).map_err(|e| Error::invalid(format!("the request body: {e}")))
}

fn uuid(seg: &str) -> Result<Uuid> {
    seg.parse().map_err(|_| Error::NotFound("record".into()))
}

/// Who sees what is the Operations rule: a members-only site is closed to everyone not listed. Here and
/// wherever IoT Edge reads devices, `open` is what [`ferrum_ops::site::open_sites`] gave whoever asks
/// (null for every site), and a device `d` is theirs to see when `(open is null or d.site is null or
/// d.site = any(open))`: a device of no site is everyone's.
async fn open_gateways(k: &Kernel, ctx: &Ctx) -> Result<Value> {
    let open = ferrum_ops::site::open_sites(k, ctx).await?;
    let mut tx = k.db.tenant_tx(ctx.tenant).await?;
    let gateways: Value = sqlx::query_scalar(
        "select coalesce(jsonb_agg(jsonb_build_object('id', d.id, 'code', d.device_code, 'name', d.device_name, 'lifecycle', d.lifecycle, 'site', s.site_name, \
           'last_seen_at', g.seen_at, 'silent_secs', extract(epoch from now() - o.last_seen_at)::int8, 'links', coalesce(g.links, '[]'), 'problems', coalesce(g.problems, '[]'), \
           'runtime', g.runtime, 'config_version', g.config_version, \
           'devices', (select count(*) from e_device c where c.tenant_id = d.tenant_id and c.gateway = d.id)) order by d.device_code), '[]') \
         from e_device d left join e_site s on s.tenant_id = d.tenant_id and s.id = d.site \
         left join edge_gateway g on g.tenant_id = d.tenant_id and g.device_id = d.id \
         left join op_gateway o on o.tenant_id = d.tenant_id and o.device_id = d.id \
         where d.tenant_id = $1 and d.kind = 'Gateway' and d.lifecycle <> 'Retired' and ($2::uuid[] is null or d.site is null or d.site = any($2))",
    )
    .bind(ctx.tenant)
    .bind(open.as_deref())
    .fetch_one(&mut *tx)
    .await?;
    let alarms: Vec<(Option<String>, i64)> = sqlx::query_as(
        "select a.severity, count(*) from e_edge_alarm a left join e_device d on d.tenant_id = a.tenant_id and d.id = a.device \
         where a.tenant_id = $1 and a.status <> 'Cleared' and ($2::uuid[] is null or d.site is null or d.site = any($2)) group by a.severity",
    )
    .bind(ctx.tenant)
    .bind(open.as_deref())
    .fetch_all(&mut *tx)
    .await?;
    let counts: (i64, i64, i64) = sqlx::query_as(
        "select (select count(*) from e_device d where d.tenant_id = $1 and d.lifecycle = 'Active' and ($2::uuid[] is null or d.site is null or d.site = any($2))), \
                (select count(*) from e_device d where d.tenant_id = $1 and d.edge_definition is not null and ($2::uuid[] is null or d.site is null or d.site = any($2))), \
                (select count(*) from e_device_definition where tenant_id = $1 and status = 'Published')",
    )
    .bind(ctx.tenant)
    .bind(open.as_deref())
    .fetch_one(&mut *tx)
    .await?;
    let strangers: Value = sqlx::query_scalar(
        "select coalesce(jsonb_agg(jsonb_build_object('gateway', s.gateway_id, 'gateway_name', d.device_name, 'code', s.code, 'last_seen_at', s.last_seen_at) order by s.last_seen_at desc), '[]') from edge_stranger s \
         join e_device d on d.tenant_id = s.tenant_id and d.id = s.gateway_id \
         where s.tenant_id = $1 and not exists (select 1 from e_device x where x.tenant_id = s.tenant_id and x.device_code = s.code) \
           and ($2::uuid[] is null or d.site is null or d.site = any($2))",
    )
    .bind(ctx.tenant)
    .bind(open.as_deref())
    .fetch_one(&mut *tx)
    .await?;
    // The operator's limit, if there is one, and how today stands: reaching it holds readings back.
    let allowance: Option<Value> = sqlx::query_scalar(
        "select jsonb_build_object('per_day', (t.quotas->>'measurements_per_day')::bigint, 'today', \
           coalesce((select quantity from usage_day u where u.tenant_id = t.id and u.day = current_date and u.meter = 'measurements'), 0)) \
         from tenant t where t.id = $1 and t.quotas ? 'measurements_per_day'",
    )
    .bind(ctx.tenant)
    .fetch_optional(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(
        json!({"gateways": gateways, "alarms": alarms.into_iter().map(|(s, n)| (s.unwrap_or_default(), n)).collect::<std::collections::BTreeMap<_, _>>(), "devices": counts.0, "defined": counts.1, "definitions": counts.2, "strangers": strangers, "allowance": allowance}),
    )
}

/// One count of the fleet as the caller may see it, the overview's own (sites closed to them are left out): a tile of
/// the "IoT Edge overview" dashboard.
pub(crate) async fn figure(k: &Kernel, ctx: &Ctx, what: &str) -> Result<Value> {
    let overview = open_gateways(k, ctx).await?;
    let gateways = overview["gateways"].as_array().map(Vec::as_slice).unwrap_or_default();
    let alarms = overview["alarms"].as_object();
    let value = match what {
        "alarms" => alarms.map_or(0, |a| a.values().filter_map(Value::as_i64).sum()),
        "critical_alarms" => alarms.and_then(|a| a.get("Critical")).and_then(Value::as_i64).unwrap_or(0),
        "devices" => overview["devices"].as_i64().unwrap_or(0),
        "gateways" => gateways.len() as i64,
        // The Home page's own test of a heard gateway: heard in the last two minutes.
        "gateways_silent" => gateways.iter().filter(|g| g["silent_secs"].as_i64().is_none_or(|secs| secs >= 120)).count() as i64,
        "strangers" => overview["strangers"].as_array().map_or(0, Vec::len) as i64,
        _ => return Err(Error::field("what", "one of: alarms, critical_alarms, devices, gateways, gateways_silent, strangers")),
    };
    Ok(json!({"value": value}))
}

/// How many alarms were raised each day (UTC) of the last `days` (1 to 90; 14 when none is given), on the sites open to
/// the caller, every day of the range present, today marked partial.
pub(crate) async fn alarms_by_day(k: &Kernel, ctx: &Ctx, days: i64) -> Result<Value> {
    let days = if days <= 0 { 14 } else { days.min(90) };
    let open = ferrum_ops::site::open_sites(k, ctx).await?;
    let today = chrono::Utc::now().date_naive();
    let first = today - chrono::Duration::days(days - 1);
    let from = first.and_hms_opt(0, 0, 0).unwrap_or_default().and_utc();
    let mut tx = k.db.tenant_tx(ctx.tenant).await?;
    let rows: Vec<(chrono::NaiveDate, i64)> = sqlx::query_as(
        "select date_trunc('day', a.raised_at at time zone 'UTC')::date, count(*) from e_edge_alarm a \
         left join e_device d on d.tenant_id = a.tenant_id and d.id = a.device \
         where a.tenant_id = $1 and a.raised_at >= $3 and ($2::uuid[] is null or d.site is null or d.site = any($2)) group by 1 order by 1",
    )
    .bind(ctx.tenant)
    .bind(open.as_deref())
    .bind(from)
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    let points: Vec<Value> = (0..days)
        .map(|n| {
            let day = first + chrono::Duration::days(n);
            let value = rows.iter().find(|(d, _)| *d == day).map_or(0, |(_, count)| *count);
            let mut point = json!({"start": format!("{day}T00:00:00Z"), "value": value});
            if day == today {
                point["partial"] = json!(true);
            }
            point
        })
        .collect();
    Ok(json!({"points": points}))
}

/// Reads a sample by a definition, with no device attached. What the screen shows a person writing
/// one, and the same code a gateway will run.
pub(crate) fn try_definition(req: &Value) -> Value {
    let text = req["body"].as_str().unwrap_or_default();
    let compiled = match driver::parse(text) {
        Ok(c) => c,
        Err(why) => return json!({"ok": false, "error": why}),
    };
    let sample: Vec<u8> = match (req["sample"].as_str(), req["sample_hex"].as_str()) {
        (_, Some(h)) => match hex::decode(h.replace(' ', "")) {
            Ok(b) => b,
            Err(e) => return json!({"ok": false, "error": format!("the sample: {e}")}),
        },
        (Some(t), None) => t.as_bytes().to_vec(),
        (None, None) => Vec::new(),
    };
    let decoded: Vec<Value> = compiled
        .decode(req["topic"].as_str().unwrap_or_default(), &sample)
        .into_iter()
        .map(|d| match d {
            driver::Decoded::Metric { device, metric, value, unit, .. } => {
                json!({"kind": "metric", "device": device, "name": metric, "value": value, "unit": unit})
            }
            driver::Decoded::State { device, state } => json!({"kind": "state", "device": device, "value": state}),
            driver::Decoded::Attribute { device, key, value } => json!({"kind": "attribute", "device": device, "name": key, "value": value}),
            driver::Decoded::Event { device, name, value } => json!({"kind": "event", "device": device, "name": name, "value": value}),
        })
        .collect();
    let d = &compiled.definition;
    json!({"ok": true, "name": d.name, "connect": d.connect, "commands": d.commands.keys().collect::<Vec<_>>(), "polls": d.poll.len(), "reads": d.read.len(), "decoded": decoded})
}

async fn device(k: &Kernel, ctx: &Ctx, id: Uuid) -> Result<Value> {
    let open = ferrum_ops::site::open_sites(k, ctx).await?;
    let latest = telemetry::latest(k, ctx, id).await?;
    let mut tx = k.db.tenant_tx(ctx.tenant).await?;
    let attributes: Value = sqlx::query_scalar(
        "select coalesce(jsonb_agg(jsonb_build_object('key', key, 'value', value, 'reported_at', reported_at, 'desired', desired, 'desired_at', desired_at, 'in_step', desired is null or value is not distinct from desired) order by key), '[]') \
         from edge_attribute where tenant_id = $1 and device_id = $2",
    )
    .bind(ctx.tenant)
    .bind(id)
    .fetch_one(&mut *tx)
    .await?;
    let alarms: Value = sqlx::query_scalar(
        "select coalesce(jsonb_agg(jsonb_build_object('id', id, 'summary', summary, 'severity', severity, 'status', status, 'raised_at', raised_at) order by raised_at desc), '[]') \
         from e_edge_alarm where tenant_id = $1 and device = $2 and status <> 'Cleared'",
    )
    .bind(ctx.tenant)
    .bind(id)
    .fetch_one(&mut *tx)
    .await?;
    let events: Value = sqlx::query_scalar("select coalesce(jsonb_agg(e order by at desc), '[]') from (select name, value, at from edge_event where tenant_id = $1 and device_id = $2 order by at desc limit 50) e")
        .bind(ctx.tenant)
        .bind(id)
        .fetch_one(&mut *tx)
        .await?;
    let related: Value = sqlx::query_scalar(
        "select coalesce(jsonb_agg(jsonb_build_object('id', r.id, 'relation', r.relation, 'to', r.other, 'code', o.device_code, 'name', o.device_name, 'out', r.out) order by r.relation, o.device_code), '[]') \
         from (select id, relation, to_device as other, true as out from e_edge_relation where tenant_id = $1 and from_device = $2 \
               union all select id, relation, from_device, false from e_edge_relation where tenant_id = $1 and to_device = $2) r \
         join e_device o on o.tenant_id = $1 and o.id = r.other where ($3::uuid[] is null or o.site is null or o.site = any($3))",
    )
    .bind(ctx.tenant)
    .bind(id)
    .bind(open.as_deref())
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(json!({"latest": latest, "attributes": attributes, "alarms": alarms, "events": events, "related": related}))
}

/// Asks for an attribute. This is a command like any other: the device's definition says what
/// `set.{key}` means, it goes through the ledger, and the attribute stays out of step until the
/// device itself reports the new value. Whoever asks reaches only a device of a site open to them:
/// the route checks one asked for by id, and a bulk ask chooses only those.
pub async fn desire(k: &Kernel, ctx: &Ctx, id: Uuid, key: &str, value: &Value, dedupe: Option<String>) -> Result<Value> {
    let mut tx = k.db.tenant_tx(ctx.tenant).await?;
    let done = desire_in(&mut tx, ctx, id, key, value, dedupe).await?;
    tx.commit().await?;
    Ok(done)
}

/// The same, in a transaction someone else commits (the gate's, for `Device.set_desired`).
pub async fn desire_in(tx: &mut ferrum_kernel::Tx, ctx: &Ctx, id: Uuid, key: &str, value: &Value, dedupe: Option<String>) -> Result<Value> {
    sqlx::query(
        "insert into edge_attribute (tenant_id, device_id, key, desired, desired_at, desired_by) values ($1, $2, $3, $4, now(), $5) \
         on conflict (tenant_id, device_id, key) do update set desired = excluded.desired, desired_at = excluded.desired_at, desired_by = excluded.desired_by",
    )
    .bind(ctx.tenant)
    .bind(id)
    .bind(key)
    .bind(value)
    .bind(&ctx.email)
    .execute(&mut **tx)
    .await?;
    let issued = commands::issue(
        tx,
        ctx,
        NewCommand {
            target: id,
            operation: format!("set.{key}"),
            schema_version: 1,
            payload: json!({"key": key, "value": value}),
            expires_in_secs: 3600,
            dedupe_key: dedupe,
            issuer: Issuer::Person,
            ..Default::default()
        },
    )
    .await?;
    Ok(json!({"command": issued.id, "state": issued.state.as_str()}))
}

fn token_hash(token: &str) -> String {
    hex::encode(Sha256::digest(token.as_bytes()))
}

/// A secret for a device, shown once. It is long enough that a plain hash is all it needs.
fn new_secret() -> String {
    let mut bytes = [0u8; 24];
    rand::rng().fill_bytes(&mut bytes);
    hex::encode(bytes)
}

/// A certificate's fingerprint: given as one, or worked out from the PEM of the certificate. A
/// private key pasted here by mistake is refused and not looked at.
fn fingerprint_of(text: &str) -> Result<String> {
    let text = text.trim();
    if text.len() == 64 && text.chars().all(|c| c.is_ascii_hexdigit()) {
        return Ok(text.to_lowercase());
    }
    let begin = "-----BEGIN CERTIFICATE-----";
    let inner = text
        .strip_prefix(begin)
        .and_then(|t| t.split("-----END CERTIFICATE-----").next())
        .ok_or_else(|| Error::field("certificate", "a certificate in PEM, or its SHA-256 fingerprint"))?;
    let clean: String = inner.chars().filter(|c| !c.is_whitespace()).collect();
    let der = base64::engine::general_purpose::STANDARD.decode(clean).map_err(|_| Error::field("certificate", "that certificate cannot be read"))?;
    Ok(hex::encode(Sha256::digest(der)))
}

/// How a device proves who it is. A secret is shown once, and only its hash is kept here or goes to
/// a gateway. Each kind replaces the one before it, and a gateway hears of it at its next exchange,
/// which ends any connection made with the old one.
pub(crate) async fn credentials(k: &Kernel, ctx: &Ctx, tx: &mut ferrum_kernel::Tx, id: Uuid, b: &Value) -> Result<Value> {
    let text = |key: &str| b[key].as_str().map(str::trim).filter(|t| !t.is_empty()).map(str::to_string);
    let mut v = Doc::new();
    let answer = match b["kind"].as_str() {
        Some("token") => {
            let token = new_secret();
            v.insert("edge_token_hash".into(), json!(token_hash(&token)));
            json!({"token": token})
        }
        Some("password") => {
            let (client_id, username) = (text("client_id"), text("username"));
            if client_id.is_none() && username.is_none() {
                return Err(Error::field("username", "a password goes with a client id, a user name or both"));
            }
            let password = new_secret();
            v.insert("edge_client_id".into(), json!(client_id));
            v.insert("edge_username".into(), json!(username));
            v.insert("edge_password_hash".into(), json!(token_hash(&password)));
            json!({"client_id": client_id, "username": username, "password": password})
        }
        Some("certificate") => {
            let fingerprint = fingerprint_of(&text("certificate").ok_or_else(|| Error::field("certificate", "which certificate?"))?)?;
            v.insert("edge_certificate".into(), json!(fingerprint));
            json!({"fingerprint": fingerprint})
        }
        _ => return Err(Error::field("kind", "token, password or certificate")),
    };
    if let Some(fingerprint) = answer["fingerprint"].as_str() {
        let taken: Option<i32> = sqlx::query_scalar("select 1 from e_device where tenant_id = $1 and edge_certificate = $2 and id <> $3")
            .bind(ctx.tenant)
            .bind(fingerprint)
            .bind(id)
            .fetch_optional(&mut **tx)
            .await?;
        if taken.is_some() {
            return Err(Error::field("certificate", "another device has that certificate"));
        }
    }
    k.set_values_tx(&sys(ctx), tx, "Device", id, v).await?;
    audit::record(tx, ctx, "Device", id, "edge.credentials_issued", None, json!({"kind": b["kind"]})).await?;
    Ok(answer)
}

/// Takes away one way of proving who it is, or all of them.
pub(crate) async fn revoke(k: &Kernel, ctx: &Ctx, tx: &mut ferrum_kernel::Tx, id: Uuid, kind: Option<&str>) -> Result<Value> {
    let mut v = Doc::new();
    for (name, fields) in
        [("token", &["edge_token_hash"][..]), ("password", &["edge_client_id", "edge_username", "edge_password_hash"]), ("certificate", &["edge_certificate"])]
    {
        if kind.is_none_or(|k| k == name) {
            for f in fields {
                v.insert((*f).into(), Value::Null);
            }
        }
    }
    k.set_values_tx(&sys(ctx), tx, "Device", id, v).await?;
    audit::record(tx, ctx, "Device", id, "edge.credentials_revoked", None, json!({"kind": kind})).await?;
    Ok(json!({"revoked": true}))
}

/// Lets devices of a definition add themselves, with a key and secret every one of them holds, or
/// stops that. The secret is shown once.
/// `Device.issue_credentials`, `revoke_credentials` and `settle_charging`, which IoT Edge adds to the platform's
/// Device. They take the roles the routes always did (Edge Engineer; Edge Engineer or Ops Manager to settle), whatever
/// else grants on devices, and a device of a site closed to the caller is not there for them.
pub struct DeviceHook;

#[async_trait]
impl ferrum_kernel::DocHook for DeviceHook {
    fn name(&self) -> &'static str {
        "edge.device"
    }

    async fn collection(&self, hc: &mut ferrum_kernel::HookCtx<'_>, name: &str, params: &Value) -> Result<Option<Value>> {
        match name {
            "claim_device" | "claim_stranger" => Self::claims(hc, name, params).await,
            "import_devices" | "install_solution" => Self::bulk(hc, name, params).await,
            _ => Ok(None),
        }
    }

    async fn action(&self, hc: &mut ferrum_kernel::HookCtx<'_>, name: &str, doc: &Doc, params: &Value) -> Result<Option<Value>> {
        if !["issue_credentials", "revoke_credentials", "settle_charging", "set_desired"].contains(&name) {
            return Ok(None);
        }
        // Asking a device for a setting is the ledger's to allow (it asks for the dispatch role), as the route always left it.
        if name != "set_desired" {
            may(hc.ctx, if name == "settle_charging" { SETTLE } else { ENGINEER })?;
        }
        let id = ferrum_domain::util::id(doc, "id").ok_or_else(|| Error::internal("no id"))?;
        ferrum_ops::site::device_site(hc.kernel, hc.ctx, id).await?;
        Ok(Some(match name {
            "settle_charging" => {
                let session = params["session"].as_str().and_then(|s| s.parse::<Uuid>().ok()).ok_or_else(|| Error::field("session", "the id of a session"))?;
                let energy_wh = match &params["energy_wh"] {
                    Value::Null => None,
                    Value::String(t) => Some(t.trim().parse::<f64>().map_err(|_| Error::field("energy_wh", "a number of watt-hours"))?),
                    v => Some(v.as_f64().ok_or_else(|| Error::field("energy_wh", "a number of watt-hours"))?),
                };
                let s = crate::charging::Settle {
                    reference: params["reference"].as_str().unwrap_or_default().to_string(),
                    energy_wh,
                    note: params["note"].as_str().map(str::to_string),
                };
                crate::charging::settle(hc.ctx, hc.tx, id, session, s).await?
            }
            "set_desired" => {
                let key =
                    params["key"].as_str().map(str::trim).filter(|k| !k.is_empty() && k.len() <= 200).ok_or_else(|| Error::field("key", "which attribute?"))?;
                desire_in(hc.tx, hc.ctx, id, key, &json_param(params, "value")?, None).await?
            }
            "issue_credentials" => credentials(hc.kernel, hc.ctx, hc.tx, id, params).await?,
            _ => revoke(hc.kernel, hc.ctx, hc.tx, id, params["kind"].as_str().filter(|k| !k.is_empty())).await?,
        }))
    }
}

impl DeviceHook {
    /// Many at once: each row is its own transaction (one that cannot says why and the rest go on), so these use the
    /// kernel and not the gate's transaction. Edge Engineer's, as the routes took.
    async fn bulk(hc: &mut ferrum_kernel::HookCtx<'_>, name: &str, params: &Value) -> Result<Option<Value>> {
        let (k, ctx) = (hc.kernel, hc.ctx);
        Ok(Some(match name {
            "import_devices" => {
                may(ctx, ENGINEER)?;
                fleet::import(k, ctx, &json!({"csv": params["csv"], "tokens": params["tokens"]})).await?
            }
            _ => {
                may(ctx, ENGINEER)?;
                let bundle = match params["name"].as_str().filter(|n| !n.is_empty()) {
                    Some(name) => crate::bundles::shipped().into_iter().find(|s| s.name == name).ok_or_else(|| Error::NotFound(format!("solution {name}")))?,
                    None => serde_json::from_value(json_param(params, "bundle")?).map_err(|e| Error::invalid(format!("that bundle: {e}")))?,
                };
                crate::bundles::install(k, ctx, &bundle).await?
            }
        }))
    }

    /// `Device.claim_device` and `claim_stranger`: no record yet, Edge Engineer as the routes took.
    async fn claims(hc: &mut ferrum_kernel::HookCtx<'_>, name: &str, params: &Value) -> Result<Option<Value>> {
        if !["claim_device", "claim_stranger"].contains(&name) {
            return Ok(None);
        }
        may(hc.ctx, ENGINEER)?;
        Ok(Some(match name {
            "claim_device" => {
                let text = |key: &str| params[key].as_str().unwrap_or_default();
                fleet::claim(hc.kernel, hc.ctx, hc.tx, text("code"), text("secret")).await?
            }
            _ => claim(hc.kernel, hc.ctx, hc.tx, params).await?,
        }))
    }
}

/// `DeviceDefinition.allow_joining` and `stop_joining`, in the gate's transaction.
pub(crate) async fn allow_joining(tx: &mut ferrum_kernel::Tx, ctx: &Ctx, id: Uuid, allow: bool) -> Result<Value> {
    let (key, secret) = (allow.then(new_secret), allow.then(new_secret));
    let done = sqlx::query("update e_device_definition set provision_key = $3, provision_hash = $4 where tenant_id = $1 and id = $2")
        .bind(ctx.tenant)
        .bind(id)
        .bind(&key)
        .bind(secret.as_deref().map(token_hash))
        .execute(&mut **tx)
        .await?
        .rows_affected();
    if done == 0 {
        return Err(Error::NotFound("definition".into()));
    }
    audit::record(tx, ctx, "DeviceDefinition", id, if allow { "edge.joining_allowed" } else { "edge.joining_stopped" }, None, json!({})).await?;
    Ok(json!({"key": key, "secret": secret}))
}

/// How a device connects, for a person setting one up. No secret is in here.
async fn connection(k: &Kernel, ctx: &Ctx, id: Uuid) -> Result<Value> {
    let mut tx = k.db.tenant_tx(ctx.tenant).await?;
    let row: Option<(Option<String>, Option<String>, Option<String>, Option<String>, Option<String>, Option<String>, Option<String>)> = sqlx::query_as(
        "select f.published_body, d.edge_token_hash, d.edge_client_id, d.edge_username, d.edge_password_hash, d.edge_certificate, d.edge_connect \
         from e_device d left join e_device_definition f on f.tenant_id = d.tenant_id and f.id = d.edge_definition where d.tenant_id = $1 and d.id = $2",
    )
    .bind(ctx.tenant)
    .bind(id)
    .fetch_optional(&mut *tx)
    .await?;
    tx.commit().await?;
    let Some((body, token, client_id, username, password, certificate, connect)) = row else { return Err(Error::NotFound("device".into())) };
    let compiled = body.as_deref().and_then(|b| driver::parse(b).ok());
    let definition = compiled.as_ref().map(|c| &c.definition);
    let calls_in = definition.is_some_and(|d| d.api.is_some());
    let mut addresses: Vec<String> = definition.map(|d| d.connect.iter().chain(&d.also).cloned().collect()).unwrap_or_default();
    if let Some(own) = connect.filter(|c| !c.is_empty()) {
        addresses = vec![own];
    }
    Ok(json!({
        "calls_in": calls_in,
        "addresses": addresses,
        "token": token.is_some(),
        "password": password.is_some(),
        "client_id": client_id,
        "username": username,
        "certificate": certificate,
    }))
}

/// `Device.claim_stranger`, in the gate's transaction.
async fn claim(k: &Kernel, ctx: &Ctx, tx: &mut ferrum_kernel::Tx, b: &Value) -> Result<Value> {
    let gateway = uuid(b["gateway"].as_str().unwrap_or_default())?;
    let code = b["code"].as_str().unwrap_or_default().trim();
    if code.is_empty() {
        return Err(Error::field("code", "which device?"));
    }
    let site: Option<Option<Uuid>> =
        sqlx::query_scalar("select site from e_device where tenant_id = $1 and id = $2").bind(ctx.tenant).bind(gateway).fetch_optional(&mut **tx).await?;
    let site = site.ok_or_else(|| Error::NotFound("gateway".into()))?;
    let doc = json!({"device_name": b["name"].as_str().unwrap_or(code), "device_code": code, "kind": b["kind"].as_str().unwrap_or("Machine"), "site": site, "gateway": gateway, "edge_definition": b["definition"]});
    let made = k.insert_tx(ctx, tx, "Device", doc.as_object().cloned().unwrap_or_default()).await?;
    sqlx::query("delete from edge_stranger where tenant_id = $1 and gateway_id = $2 and code = $3")
        .bind(ctx.tenant)
        .bind(gateway)
        .bind(code)
        .execute(&mut **tx)
        .await?;
    Ok(json!({"id": made.get("id")}))
}

async fn alarm_list(k: &Kernel, ctx: &Ctx, all: bool) -> Result<Value> {
    let open = ferrum_ops::site::open_sites(k, ctx).await?;
    let mut tx = k.db.tenant_tx(ctx.tenant).await?;
    let rows: Value = sqlx::query_scalar(
        "select coalesce(jsonb_agg(r order by r.raised_at desc), '[]') from ( \
           select a.id, a.summary, a.severity, a.status, a.raised_at, a.cleared_at, a.acknowledged_by, a.acknowledged_at, a.note, a.value, a.device, d.device_code as code, \
             a.assignee_email, a.shelved_until, f.flow_name as flow, r.rule_name as rule \
           from e_edge_alarm a left join e_device d on d.tenant_id = a.tenant_id and d.id = a.device \
           left join e_edge_flow f on f.tenant_id = a.tenant_id and f.id = a.flow \
           left join e_edge_rule r on r.tenant_id = a.tenant_id and r.id = a.rule \
           where a.tenant_id = $1 and ($2 or a.status <> 'Cleared') and ($3::uuid[] is null or d.site is null or d.site = any($3)) \
           order by a.raised_at desc limit 300) r",
    )
    .bind(ctx.tenant)
    .bind(all)
    .bind(open.as_deref())
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(json!({"alarms": rows}))
}

/// Robots and what they last said. A position may be a metric or an attribute, whichever suited the
/// definition, so anything a definition can read can be drawn.
/// A link to a dashboard for people with no account. Only its hash is kept, so the link is shown once,
/// and a new one ends the old one.
/// `EdgeDashboard.share`, in the gate's transaction.
pub(crate) async fn share(tx: &mut ferrum_kernel::Tx, ctx: &Ctx, id: Uuid) -> Result<Value> {
    let mut raw = [0u8; 24];
    rand::rng().fill_bytes(&mut raw);
    let token = hex::encode(raw);
    set_share(tx, ctx, id, Some(&token_hash(&token))).await?;
    Ok(json!({"token": token}))
}

/// `EdgeDashboard.unshare` with no hash.
pub(crate) async fn set_share(tx: &mut ferrum_kernel::Tx, ctx: &Ctx, id: Uuid, hash: Option<&str>) -> Result<()> {
    let done = sqlx::query(
        "update e_edge_dashboard set shared_hash = $3, shared_at = case when $3::text is null then null else now() end where tenant_id = $1 and id = $2",
    )
    .bind(ctx.tenant)
    .bind(id)
    .bind(hash)
    .execute(&mut **tx)
    .await?
    .rows_affected();
    if done == 0 {
        return Err(Error::NotFound("dashboard".into()));
    }
    audit::record(tx, ctx, "EdgeDashboard", id, if hash.is_some() { "edge.board_shared" } else { "edge.board_unshared" }, None, json!({})).await?;
    Ok(())
}

/// What a shared dashboard shows. The link is the whole of the visitor's right: it reads what the
/// saved layout reads, the controls are left out, and nothing in the request changes either.
async fn shared(k: &Kernel, req: &SiteRequest, token: &str) -> Result<SiteResponse> {
    let mut tx = k.db.tenant_tx(req.tenant).await?;
    let row: Option<(String, Option<String>)> = sqlx::query_as("select dashboard_name, body from e_edge_dashboard where tenant_id = $1 and shared_hash = $2")
        .bind(req.tenant)
        .bind(token_hash(token))
        .fetch_optional(&mut *tx)
        .await?;
    tx.commit().await?;
    let Some((name, Some(body))) = row else { return Ok(SiteResponse::json(404, &json!({"error": "this link does not lead anywhere"}))) };
    let ctx = Ctx::system(req.tenant, k.registry.schema(req.tenant).await?);
    Ok(ok(laid_out(k, &ctx, &name, &body).await?))
}

/// A dashboard for someone with no roles: what the saved layout reads, without its controls, since
/// a command takes someone who may give it.
pub(crate) async fn laid_out(k: &Kernel, ctx: &Ctx, name: &str, body: &str) -> Result<Value> {
    let mut board = crate::data::check(body).map_err(Error::invalid)?;
    if let Some(widgets) = board["widgets"].as_array_mut() {
        widgets.retain(|w| !crate::data::CONTROLS.contains(&w["type"].as_str().unwrap_or_default()));
    }
    let plan = crate::data::plan(&board, &Map::new(), board["last_secs"].as_i64().unwrap_or(3600));
    let data = crate::data::board(k, ctx, &plan).await?;
    Ok(json!({"name": name, "board": board, "data": data}))
}

pub(crate) async fn history(k: &Kernel, ctx: &Ctx, id: Uuid, req: &SiteRequest) -> Result<Value> {
    let text = |key: &str| req.query.get(key).and_then(Value::as_str);
    let when = |key: &str, default: DateTime<Utc>| text(key).map_or(Ok(default), |t| t.parse().map_err(|_| Error::field(key, "that is not a time")));
    let to = when("to", Utc::now())?;
    let from = when("from", to - chrono::Duration::hours(1))?;
    let metrics: Vec<String> = text("metrics").unwrap_or_default().split(',').map(str::trim).filter(|m| !m.is_empty()).map(str::to_string).collect();
    let points = text("points").and_then(|p| p.parse().ok()).unwrap_or(300);
    crate::data::history(k, ctx, id, &metrics, from, to, points).await
}

async fn signed_in(k: &Kernel, ctx: &Ctx, req: &SiteRequest) -> Result<SiteResponse> {
    let path = req.path.trim_matches('/').to_string();
    let parts: Vec<&str> = path.split('/').collect();
    // A device of a site closed to whoever asks, or an alarm about one, is not there for them, whatever
    // they ask of it: Operations' rule, asked once here for every route that names one by id.
    if let [what @ ("devices" | "alarms"), id, ..] = parts.as_slice()
        && let Ok(id) = id.parse::<Uuid>()
    {
        let device = match *what {
            "alarms" => {
                let mut tx = k.db.tenant_tx(ctx.tenant).await?;
                let device: Option<Option<Uuid>> = sqlx::query_scalar("select device from e_edge_alarm where tenant_id = $1 and id = $2")
                    .bind(ctx.tenant)
                    .bind(id)
                    .fetch_optional(&mut *tx)
                    .await?;
                tx.commit().await?;
                device.flatten()
            }
            _ => Some(id),
        };
        if let Some(device) = device {
            ferrum_ops::site::device_site(k, ctx, device).await?;
        }
    }
    let value = match (req.method.as_str(), parts.as_slice()) {
        // Answered by who is asking: portal people hold no roles, and none is needed here.
        (_, ["portal", rest @ ..]) => crate::portal::answer(k, ctx, req, rest).await?,
        ("GET", ["overview"]) => {
            may(ctx, READ)?;
            open_gateways(k, ctx).await?
        }
        ("GET", ["templates"]) => {
            may(ctx, READ)?;
            json!({"templates": crate::templates::all()})
        }
        ("POST", ["definitions", "try"]) => {
            let b = body(req)?;
            let tried =
                vec![("body", b["body"].clone()), ("topic", b["topic"].clone()), ("sample", b["sample"].clone()), ("sample_hex", b["sample_hex"].clone())];
            through(k, ctx, req, "edge.device_definition.try_definition", None::<Uuid>, given(tried)).await?
        }
        ("POST", ["flows", "try"]) => {
            let b = body(req)?;
            let tried = vec![("body", b["body"].clone()), ("script", as_text(&b["script"])), ("until", b["until"].clone())];
            through(k, ctx, req, "edge.edge_flow.try_flow", None::<Uuid>, given(tried)).await?
        }
        ("GET", ["flows", id, "versions"]) => {
            may(ctx, READ)?;
            crate::platform_flows::versions(k, ctx, uuid(id)?).await?
        }
        ("GET", ["flows", id, "traces"]) => {
            may(ctx, READ)?;
            let since = req.query.get("since").and_then(Value::as_str).and_then(|t| t.parse::<DateTime<Utc>>().ok());
            crate::platform_flows::traces(k, ctx, uuid(id)?, since).await?
        }
        ("POST", ["flows", id, "simulate"]) => {
            let b = body(req)?;
            let script = if b["script"].is_null() { Value::Null } else { json!(b["script"].to_string()) };
            through(k, ctx, req, "edge.edge_flow.simulate", uuid(id)?, json!({"script": script, "until": b["until"]})).await?
        }
        ("GET", ["devices"]) => {
            may(ctx, READ)?;
            fleet::list(k, ctx, &fleet::Selection::from_query(&req.query)).await?
        }
        ("POST", ["devices", "claim"]) => {
            let b = body(req)?;
            through(k, ctx, req, "edge.device.claim_device", None::<Uuid>, json!({"code": b["code"], "secret": b["secret"]})).await?
        }
        ("GET", ["solutions"]) => {
            may(ctx, READ)?;
            json!({"solutions": crate::bundles::shipped()})
        }
        ("POST", ["solutions", "install"]) => {
            let b = body(req)?;
            through(k, ctx, req, "edge.device.install_solution", None::<Uuid>, given(vec![("name", b["name"].clone()), ("bundle", as_text(&b["bundle"]))]))
                .await?
        }
        ("GET", ["solutions", "export"]) => {
            may(ctx, ENGINEER)?;
            let name = req.query.get("name").and_then(Value::as_str).unwrap_or("Exported");
            serde_json::to_value(crate::bundles::export(k, ctx, name).await?).map_err(|e| Error::internal(e.to_string()))?
        }
        ("GET", ["rollouts", id]) => {
            may(ctx, READ)?;
            crate::firmware::progress(k, ctx, uuid(id)?).await?
        }
        ("GET", ["charging"]) => {
            may(ctx, READ)?;
            let device = req.query.get("device").and_then(Value::as_str).map(uuid).transpose()?;
            crate::charging::list(k, ctx, device).await?
        }
        ("POST", ["charging", id, "settle"]) => {
            let session = uuid(id)?;
            let mut tx = k.db.tenant_tx(ctx.tenant).await?;
            let charger: Option<Uuid> = sqlx::query_scalar("select device_id from edge_charging_session where tenant_id = $1 and id = $2")
                .bind(ctx.tenant)
                .bind(session)
                .fetch_optional(&mut *tx)
                .await?;
            tx.commit().await?;
            let charger = charger.ok_or_else(|| Error::NotFound("session".into()))?;
            let b = body(req)?;
            let params = json!({"session": session, "reference": b["reference"], "energy_wh": b["energy_wh"], "note": b["note"]});
            through(k, ctx, req, "edge.device.settle_charging", charger, params).await?
        }
        ("GET", ["fleet"]) => {
            may(ctx, READ)?;
            fleet::health(k, ctx).await?
        }
        ("GET", ["devices", id, "twin"]) => {
            may(ctx, READ)?;
            crate::twins::twin(k, ctx, uuid(id)?).await?
        }
        ("GET", ["devices", id, "td"]) => {
            may(ctx, READ)?;
            crate::twins::thing_description(k, ctx, uuid(id)?).await?
        }
        ("GET", ["devices", id, "aas"]) => {
            may(ctx, READ)?;
            crate::twins::administration_shell(k, ctx, uuid(id)?).await?
        }
        ("GET", ["aas", rest @ ..]) => {
            may(ctx, READ)?;
            crate::twins::repository(k, ctx, rest).await?
        }
        ("GET", ["epcis", "events"]) => {
            may(ctx, READ)?;
            let when = |key: &str| req.query.get(key).and_then(Value::as_str).and_then(|t| t.parse::<DateTime<Utc>>().ok());
            let to = when("to").unwrap_or_else(Utc::now);
            crate::twins::epcis(k, ctx, when("from").unwrap_or(to - chrono::Duration::days(1)), to).await?
        }
        ("GET", ["devices", id, "availability"]) => {
            may(ctx, READ)?;
            fleet::availability(k, ctx, uuid(id)?, req.query.get("days").and_then(Value::as_str).and_then(|d| d.parse().ok()).unwrap_or(7)).await?
        }
        ("POST", ["devices", "import"]) => {
            let b = body(req)?;
            through(k, ctx, req, "edge.device.import_devices", None::<Uuid>, given(vec![("csv", b["csv"].clone()), ("tokens", b["tokens"].clone())])).await?
        }
        ("POST", ["fleet", "command"]) => {
            let b = body(req)?;
            let asks = vec![
                ("select", as_text(&b["select"])),
                ("operation", b["operation"].clone()),
                ("payload", as_text(&b["payload"])),
                ("expires_in_secs", b["expires_in_secs"].clone()),
            ];
            through(k, ctx, req, "edge.edge_fleet_request.ask_command", None::<Uuid>, given(asks)).await?
        }
        ("POST", ["fleet", "desired"]) => {
            let b = body(req)?;
            let sets = vec![("select", as_text(&b["select"])), ("key", b["key"].clone()), ("value", as_text(&b["value"]))];
            through(k, ctx, req, "edge.edge_fleet_request.ask_setting", None::<Uuid>, given(sets)).await?
        }
        ("GET", ["alarms"]) => {
            may(ctx, READ)?;
            alarm_list(k, ctx, req.query.contains_key("all")).await?
        }
        ("GET", ["devices", id]) => {
            may(ctx, READ)?;
            device(k, ctx, uuid(id)?).await?
        }
        ("GET", ["devices", id, "history"]) => {
            may(ctx, READ)?;
            history(k, ctx, uuid(id)?, req).await?
        }
        ("POST", ["boards", "data"]) => {
            let b = body(req)?;
            let asked = vec![("body", b["body"].clone()), ("vars", as_text(&b["vars"])), ("last_secs", b["last_secs"].clone())];
            through(k, ctx, req, "edge.edge_dashboard.board_data", None::<Uuid>, given(asked)).await?
        }
        ("POST", ["boards", id, "share"]) => through(k, ctx, req, "edge.edge_dashboard.share", uuid(id)?, json!({})).await?,
        ("DELETE", ["boards", id, "share"]) => through(k, ctx, req, "edge.edge_dashboard.unshare", uuid(id)?, json!({})).await?,
        ("PUT", ["devices", id, "desired"]) => {
            let b = body(req)?;
            through(k, ctx, req, "edge.device.set_desired", uuid(id)?, given(vec![("key", b["key"].clone()), ("value", as_text(&b["value"]))])).await?
        }
        ("POST", ["devices", id, "token"]) => through(k, ctx, req, "edge.device.issue_credentials", uuid(id)?, json!({"kind": "token"})).await?,
        ("POST", ["definitions", id, "provisioning"]) => through(k, ctx, req, "edge.device_definition.allow_joining", uuid(id)?, json!({})).await?,
        ("DELETE", ["definitions", id, "provisioning"]) => through(k, ctx, req, "edge.device_definition.stop_joining", uuid(id)?, json!({})).await?,
        ("GET", ["devices", id, "connection"]) => {
            may(ctx, READ)?;
            connection(k, ctx, uuid(id)?).await?
        }
        ("POST", ["devices", id, "credentials"]) => {
            let b = body(req)?;
            let params = json!({"kind": b["kind"], "client_id": b["client_id"], "username": b["username"], "certificate": b["certificate"]});
            through(k, ctx, req, "edge.device.issue_credentials", uuid(id)?, params).await?
        }
        ("DELETE", ["devices", id, "credentials"]) => {
            let kind = req.query.get("kind").cloned().unwrap_or(Value::Null);
            through(k, ctx, req, "edge.device.revoke_credentials", uuid(id)?, json!({"kind": kind})).await?
        }
        ("POST", ["strangers", "claim"]) => {
            let b = body(req)?;
            let params = json!({"gateway": b["gateway"], "code": b["code"], "name": b["name"], "kind": b["kind"], "definition": b["definition"]});
            through(k, ctx, req, "edge.device.claim_stranger", None::<Uuid>, params).await?
        }
        ("POST", ["alarms", id, "acknowledge"]) => through(k, ctx, req, "edge.edge_alarm.acknowledge", uuid(id)?, json!({"note": body(req)?["note"]})).await?,
        ("POST", ["alarms", id, "clear"]) => through(k, ctx, req, "edge.edge_alarm.clear", uuid(id)?, json!({"note": body(req)?["note"]})).await?,
        ("POST", ["alarms", id, "assign"]) => through(k, ctx, req, "edge.edge_alarm.assign", uuid(id)?, json!({"user": body(req)?["user"]})).await?,
        ("POST", ["alarms", id, "shelve"]) => {
            let minutes = body(req)?["minutes"].as_i64().unwrap_or(0);
            through(k, ctx, req, "edge.edge_alarm.shelve", uuid(id)?, json!({"minutes": minutes})).await?
        }
        ("POST", ["alarms", id, "note"]) => through(k, ctx, req, "edge.edge_alarm.comment", uuid(id)?, json!({"text": body(req)?["text"]})).await?,
        ("GET", ["alarms", id]) => {
            may(ctx, READ)?;
            crate::alarms::detail(k, ctx, uuid(id)?).await?
        }
        ("GET", ["robots"]) => {
            may(ctx, READ)?;
            json!({"robots": crate::data::robots(k, ctx).await?})
        }
        _ => return Err(Error::NotFound("route".into())),
    };
    Ok(ok(value))
}

/// Checks a flow and, given a script, shows what it would do, by the code a gateway runs.
pub(crate) fn try_flow(text: &str, used: &[(String, String)], b: &Value) -> Value {
    let compiled = match crate::whole_flow(text, used).and_then(|whole| flow::parse(&whole)) {
        Ok(f) => f,
        Err(why) => return json!({"ok": false, "error": why}),
    };
    let script: Vec<flow::Scripted> = match serde_json::from_value(b.get("script").cloned().unwrap_or(json!([]))) {
        Ok(s) => s,
        Err(e) => return json!({"ok": false, "error": format!("the script: {e}")}),
    };
    match flow::simulate(&compiled, &script, b["until"].as_i64().unwrap_or(0)) {
        Ok(moments) => json!({"ok": true, "digest": compiled.digest, "moments": moments}),
        Err(why) => json!({"ok": false, "error": why}),
    }
}

/// Simulating a version is what lets it go for review, and only a run that worked counts.
/// `EdgeFlow.simulate`, in the gate's transaction.
pub(crate) async fn simulate_flow(k: &Kernel, ctx: &Ctx, tx: &mut ferrum_kernel::Tx, id: Uuid, b: &Value) -> Result<Value> {
    let text: Option<Option<String>> =
        sqlx::query_scalar("select body from e_edge_flow where tenant_id = $1 and id = $2").bind(ctx.tenant).bind(id).fetch_optional(&mut **tx).await?;
    let text = text.ok_or_else(|| Error::NotFound("flow".into()))?.unwrap_or_default();
    let used = crate::usable_flows(tx, ctx.tenant, id).await?;
    let result = try_flow(&text, &used, b);
    let moments = result["moments"].as_array().map_or(0, Vec::len);
    if result["ok"] == json!(true) {
        if moments == 0 {
            return Ok(json!({"ok": false, "error": "nothing happened: give it a script that reaches its nodes"}));
        }
        let mut values = Doc::new();
        values.insert("simulated_digest".into(), result["digest"].clone());
        k.set_values_tx(&sys(ctx), tx, "EdgeFlow", id, values).await?;
    }
    Ok(result)
}

async fn gateway_config(k: &Kernel, req: &SiteRequest) -> Result<SiteResponse> {
    let gateway = match identity::verify(k, req).await {
        Ok(device) => device,
        Err(Refused::Clock(now)) => {
            return Ok(SiteResponse::json(401, &json!({"error": "this site's clock is too far from the server's", "server_time": now})));
        }
        Err(Refused::Key(why)) => return Ok(SiteResponse::json(401, &json!({"error": why}))),
        Err(Refused::Other(e)) => return Err(e),
    };
    let request: ConfigRequest = serde_json::from_slice(&req.body).map_err(|e| Error::invalid(format!("the request body: {e}")))?;
    let mut tx = k.db.tenant_tx(req.tenant).await?;
    let site: Option<Option<Uuid>> =
        sqlx::query_scalar("select site from e_device where tenant_id = $1 and id = $2").bind(req.tenant).bind(gateway).fetch_optional(&mut *tx).await?;
    let site = site.flatten();
    let config = config::for_gateway(&mut tx, req.tenant, gateway, site).await?;
    sqlx::query(
        "insert into edge_gateway (tenant_id, device_id, config_version, runtime, links, problems, seen_at) values ($1, $2, $3, $4, $5, $6, now()) \
         on conflict (tenant_id, device_id) do update set config_version = excluded.config_version, runtime = excluded.runtime, links = excluded.links, problems = excluded.problems, seen_at = now()",
    )
    .bind(req.tenant)
    .bind(gateway)
    .bind(&request.have)
    .bind(&request.runtime)
    .bind(&request.links)
    .bind(json!(request.problems))
    .execute(&mut *tx)
    .await?;
    crate::platform_flows::keep_traces(&mut tx, req.tenant, Some(gateway), &request.traces).await?;
    for code in request.strangers.iter().take(200) {
        sqlx::query("insert into edge_stranger (tenant_id, gateway_id, code) values ($1, $2, $3) on conflict (tenant_id, gateway_id, code) do update set last_seen_at = now()")
            .bind(req.tenant)
            .bind(gateway)
            .bind(code)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    let response = ConfigResponse { config: (config.version != request.have).then_some(config) };
    Ok(ok(serde_json::to_value(response).map_err(|e| Error::internal(e.to_string()))?))
}

/// A device that talks to us directly: a cellular sensor, another cloud's webhook. It has a token and
/// no gateway, so it gets nothing back and can command nothing.
async fn ingest(k: &Kernel, req: &SiteRequest) -> Result<SiteResponse> {
    let token = req.headers.get("x-ferrum-device-token").and_then(Value::as_str).unwrap_or_default();
    if token.len() < 32 {
        return Ok(SiteResponse::json(401, &json!({"error": "this needs a device's token"})));
    }
    let b = body(req)?;
    let at: DateTime<Utc> = b["at"].as_str().and_then(|t| t.parse().ok()).unwrap_or_else(Utc::now);
    let mut tx = k.db.tenant_tx(req.tenant).await?;
    let row: Option<(Uuid, Option<Uuid>, String)> = sqlx::query_as("select id, site, lifecycle from e_device where tenant_id = $1 and edge_token_hash = $2")
        .bind(req.tenant)
        .bind(token_hash(token))
        .fetch_optional(&mut *tx)
        .await?;
    let Some((device, Some(site), lifecycle)) = row else {
        return Ok(SiteResponse::json(401, &json!({"error": "no device has that token"})));
    };
    if matches!(lifecycle.as_str(), "Quarantined" | "Retired") {
        return Ok(SiteResponse::json(403, &json!({"error": format!("this device is {lifecycle}")})));
    }
    let now = Utc::now();
    // A sequence from the clock, so a repeat of the same reading lands once.
    let boot = Uuid::from_u128(device.as_u128() ^ 0x1);
    let batch: Vec<Measurement> = b["values"]
        .as_object()
        .map(|m| {
            m.iter()
                .filter_map(|(metric, v)| {
                    Some(Measurement {
                        device_id: device,
                        metric: metric.clone(),
                        value: v.as_f64()?,
                        unit: None,
                        source_time: at,
                        boot,
                        seq: at.timestamp_micros(),
                        quality: Quality::Good,
                        class: Class::Sample,
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    let (stored, skipped) = {
        telemetry::ensure_partitions(k, now).await?;
        telemetry::ingest(&mut tx, req.tenant, site, batch, now).await?
    };
    let mut facts = Vec::new();
    if let Some(state) = b["state"].as_str() {
        facts.push(Fact {
            fact_id: Uuid::now_v7(),
            kind: "equipment.state".into(),
            at_source: at,
            actor: None,
            body: json!({"device": device, "state": state}),
        });
    }
    for (key, value) in b["attributes"].as_object().into_iter().flatten() {
        facts.push(Fact {
            fact_id: Uuid::now_v7(),
            kind: "edge.attribute".into(),
            at_source: at,
            actor: None,
            body: json!({"device": device, "key": key, "value": value}),
        });
    }
    for f in &facts {
        ferrum_ops::sync::apply_fact(&mut tx, req.tenant, site, f).await?;
    }
    tx.commit().await?;
    Ok(ok(json!({"stored": stored, "skipped": skipped})))
}

#[async_trait]
impl Site for EdgeSite {
    async fn handle(&self, k: &Kernel, req: SiteRequest) -> Result<SiteResponse> {
        // A shared dashboard's link is the whole right, so whoever brings it is served alike: a site's
        // signed-in customer, or a member, gets what anyone with the link gets.
        if req.method == "GET"
            && let Some(token) = req.path.trim_matches('/').strip_prefix("shared/")
        {
            return shared(k, &req, token).await;
        }
        if let Some(ctx) = req.user.clone() {
            return signed_in(k, &ctx, &req).await;
        }
        let path = req.path.trim_matches('/').to_string();
        match (req.method.as_str(), path.as_str()) {
            ("POST", "config") => gateway_config(k, &req).await,
            ("POST", "ingest") => ingest(k, &req).await,
            _ => Err(Error::NotFound("route".into())),
        }
    }

    fn max_body_for(&self, _method: &str, path: &str) -> usize {
        match path.trim_matches('/') {
            "ingest" => MAX_INGEST,
            _ => 1 << 20,
        }
    }
}
