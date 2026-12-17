//! Single owner for the device token, login callback and sweep state.
//! No synchronous HTTP in a window callback. User actions are never retried.
use crate::buyer;
mod heartbeat;
mod hints;
mod migration;
use crate::{
    account::{self, Login, Record},
    prices::Book,
    Result,
};
use serde_json::{json, Value};
use std::{
    cell::RefCell,
    collections::HashSet,
    path::PathBuf,
    sync::mpsc::{self, Receiver, SyncSender},
    time::{Duration, Instant},
};
use windows_sys::Win32::{Foundation::HWND, UI::WindowsAndMessaging::*};

const DATA: &str = "/api/v1/device/data";
const MIGRATE: &str = "/api/v1/device/migrate";
const TOKEN: &str = "/api/v1/device/token";
const ACCOUNT: &str = "/api/v1/device/account";
const LOGOUT: &str = "/api/v1/device/logout";
const RENAME: &str = "/api/v1/device/rename";
const DEVICES: &str = "/api/v1/device/devices";
const STATE: &str = "/api/v1/device/state";
const SWEEP: &str = "/api/v1/device/sweep";
const TARGETS: &str = "/api/v1/device/sweep/targets";
const LIVE: &str = "/api/v1/device/sweep/targets?live=true";
const PLAN: &str = "/api/v1/device/sweep/plan";
const START: &str = "/api/v1/device/sweep/start";
const STOP: &str = "/api/v1/device/sweep/stop";
const REFUSE: &str = "/api/v1/device/sweep/refuse";
pub const DEBUG: &str = "/api/v1/remote-debug/client";
const NOT_SYNCED: &str = "云端状态暂未同步";
const REASON: &str = "本机购买需以管理员启动并在本机确认";
pub fn route(path: &str, post: bool) -> bool {
    if post {
        matches!(
            path,
            DATA | TOKEN
                | MIGRATE
                | LOGOUT
                | RENAME
                | STATE
                | START
                | STOP
                | buyer::JOIN
                | buyer::BEAT
                | buyer::RESERVE
                | buyer::SETTLE
                | buyer::LEAVE
                | REFUSE
                | DEBUG
                | crate::services::REPORT
                | crate::services::SHARE
                | crate::services::COMPARE
                | crate::grind_cloud::SETTINGS
                | crate::grind_cloud::RUN
                | crate::grind_cloud::LIVE
                | crate::assignment::CLAIM
                | crate::assignment::BEAT
                | crate::assignment::DONE
                | crate::assignment::RELEASE
        )
    } else {
        matches!(
            path,
            DATA | ACCOUNT | DEVICES | SWEEP | PLAN | TARGETS | LIVE
        )
    }
}
type Transport = fn(&str, Option<&str>, Option<Value>) -> Result<Value>;
pub fn api(path: &str, token: Option<&str>, body: Option<Value>) -> Result<Value> {
    if !route(path, body.is_some()) || token.is_none() && path != TOKEN {
        return Err("无效服务".into());
    }
    let bytes = body
        .map(|b| serde_json::to_vec(&b))
        .transpose()?
        .unwrap_or_default();
    let raw = crate::sync::request("mxd.ruit.me", path, token, &bytes, 2 * 1024 * 1024)?;
    Ok(serde_json::from_slice(&raw).map_err(|_| "服务响应无效")?)
}
fn list(v: &Value) -> &[Value] {
    v.as_array().map(Vec::as_slice).unwrap_or_default()
}
fn rules(plan: &Value, book: &Book) -> Value {
    let Some(watches) = plan["watches"].as_array() else {
        return Value::Null;
    };
    let missing = list(&plan["unpriced"]);
    let source = if missing.is_empty() {
        watches
    } else {
        plan["source_watches"].as_array().unwrap_or(watches)
    };
    let rows=source.iter().take(100).filter_map(|w|{
   let id=w["item_id"].as_u64().filter(|n|(1..=99999999).contains(n))? as u32;
   let priced=watches.iter().find(|p|p["item_id"]==id);
   let groups=list(&w["groups"]).iter().filter_map(|g|{
     if !g.is_object(){return None}
     if missing.iter().any(|m|m["item_id"]==id&&m["group_id"]==g["id"]){
       let mut copy=g.clone();copy["unpriced"]=true.into();Some(copy)
     }else{list(&priced?["groups"]).iter().find(|p|p["id"]==g["id"]).cloned()}
   }).collect::<Vec<_>>();
   (!groups.is_empty()).then(||json!({"item_id":id,"name":book.name(id),"limit":w["limit"].as_u64().unwrap_or(0),"groups":groups}))
 }).collect::<Vec<_>>();
    json!({"watches":rows})
}
fn start_body(v: &Value, local: &str) -> Result<Value> {
    let budget = v["budget"]
        .as_u64()
        .filter(|n| (1..=1_000_000_000_000).contains(n))
        .ok_or("预算无效")?;
    let minutes = v["minutes"]
        .as_u64()
        .filter(|n| (5..=10080).contains(n))
        .ok_or("时长无效")?;
    let ids = list(&v["devices"]);
    let mut unique = HashSet::new();
    if !(1..=8).contains(&ids.len())
        || !ids.iter().all(|d| {
            d.as_str()
                .is_some_and(|s| account::identifier(s) && unique.insert(s))
        })
    {
        return Err("请选择 1 至 8 台不同的设备".into());
    }
    if unique.contains(local) && !buyer::available() {
        return Err(REASON.into());
    }
    Ok(json!({"budget":budget,"minutes":minutes,"devices":ids,"scan":{"mode":"priority"}}))
}
fn executor() -> Value {
    if buyer::available() {
        json!({"ready":true,"reason":""})
    } else {
        json!({"ready":false,"reason":REASON})
    }
}
fn limits() -> Value {
    json!(crate::settings::current().sweep)
}
// This challenge is private to the worker. The renderer can never send
// "answer_invite" and a choice cannot transfer to a newer run or plan.
struct Invitation {
    nonce: String,
    snapshot: Value,
    sent: bool,
    deadline: Instant,
}
impl Invitation {
    fn scope(r: &Value, local: &str) -> Option<Value> {
        if r["participant"]["state"] != "invited"
            || r["status"] != "running"
            || !account::identifier(r["id"].as_str()?)
            || !account::identifier(r["started_by"].as_str()?)
            || r["started_by"] == local
            || !(1..=1_000_000_000_000).contains(&r["budget"].as_u64()?)
            || r["plan_version"].as_u64()? == 0
            || r["plan_stale"] != false
            || !crate::settings::current().sweep.allows(&r["plan"])
            || !buyer::valid_plan(&r["plan"])
        {
            return None;
        }
        Some(
            json!({"device":local,"run":r["id"],"from":r["started_by"],"budget":r["budget"],
           "until":r["ends_at"].as_str()?,"version":r["plan_version"],"plan":r["plan"],"limits":limits()}),
        )
    }
    fn matches(&self, r: &Value, local: &str) -> bool {
        Instant::now() < self.deadline && Self::scope(r, local).as_ref() == Some(&self.snapshot)
    }
    fn notify(&mut self, out: &SyncSender<Value>) {
        if !self.sent {
            let s = &self.snapshot;
            self.sent = out
                .try_send(json!({"invitation":self.nonce,"web":s["from"]=="web",
                "budget":s["budget"],"limits":s["limits"],"count":list(&s["plan"]["watches"]).len()}))
                .is_ok();
        }
    }
}
struct Client {
    invitation: Option<Invitation>,
    offered: Option<String>,
    csrf: String,
    home: PathBuf,
    record: Option<Record>,
    login: Option<Login>,
    send: Transport,
    run: Value,
    rules: Value,
    book: Book,
    message: String,
    settlement_warning: bool,
    refresh: Instant,
    report: heartbeat::Report,
    migration: Option<migration::Retry>,
    profile: Instant,
    state_check: Instant,
    plan: Instant,
    hints: hints::Hints,
    recent: std::collections::VecDeque<Value>,
}
impl Client {
    fn new(home: PathBuf, send: Transport) -> Result<Self> {
        let now = Instant::now();
        Ok(Self {
            invitation: None,
            offered: None,
            csrf: account::random()?,
            // A corrupt or currently unreadable device file must not
            // disable the user's explicit browser login. Import still
            // rechecks the existing file and refuses to overwrite it.
            record: Record::read(&home).unwrap_or(None),
            home,
            login: None,
            send,
            run: Value::Null,
            rules: Value::Null,
            book: Book::load(),
            message: String::new(),
            settlement_warning: false,
            refresh: now,
            report: heartbeat::Report::default(),
            migration: None,
            profile: now,
            state_check: now,
            plan: now,
            hints: hints::Hints::default(),
            recent: Default::default(),
        })
    }
    fn linked(&self) -> Result<&Record> {
        self.record.as_ref().ok_or_else(|| "请先登录账号".into())
    }
    fn forget(&mut self) -> Result<()> {
        buyer::remove();
        self.run = Value::Null;
        self.rules = Value::Null;
        self.invitation = None;
        self.offered = None;
        self.recent.clear();
        self.settlement_warning = false;
        self.message.clear();
        self.report = heartbeat::Report::default();
        if let Some(r) = self.record.take() {
            r.clear(&self.home)?;
        }
        Ok(())
    }
    fn call(&mut self, path: &str, body: Option<Value>) -> Result<Value> {
        let answer = (self.send)(path, Some(&self.linked()?.token), body);
        match answer {
            Err(e) if e.to_string() == "HTTP 401" => {
                self.forget()?;
                Err("登录已失效，请重新登录".into())
            }
            Err(e) if path == DATA => match crate::sync::watch_rejection(e.as_ref()) {
                Some(code) => Ok(json!({"error":code})),
                None => Err(e),
            },
            Err(e) if e.to_string() == "HTTP 409" => {
                Err("设备、规则或扫货状态已变化，请刷新后重试".into())
            }
            Err(e) if e.to_string() == "HTTP 429" => Err("操作太频繁，请稍后再试".into()),
            other => other,
        }
    }
    fn reconcile(&mut self) -> Result<()> {
        let result = buyer::retry(&self.home, self.linked()?, self.send);
        self.settlement_warning = result.is_err();
        result.map_err(|_| "扫货结算尚未同步，请先核对上次交易".into())
    }
    fn status(&self) -> Value {
        let Some(r) = &self.record else {
            return json!({"linked":false,"login_pending":self.login.as_ref().is_some_and(Login::active),"device":null,"account":null,"sweep":null});
        };
        let message = if self.settlement_warning {
            "扫货结算尚未同步，请先核对上次交易"
        } else {
            self.message.as_str()
        };
        json!({"linked":true,"device":r.device,"account":r.account,"sweep":{"settings":limits(),"executor":executor(),"holdings":crate::desktop::holdings(),"run":self.run,"rules":self.rules,"recent":buyer::current().map(|t|t.recent.lock().unwrap().clone()).unwrap_or_else(|| self.recent.clone()),"message":message}})
    }
    fn apply(&mut self, v: &Value) -> Result<()> {
        if let Some(t) = buyer::current() {
            self.recent = t.recent.lock().unwrap().clone();
        }
        let r = &v["run"];
        if r.is_null() || r["status"] != "running" {
            buyer::remove();
            self.invitation = None;
            if !self.run.is_null() {
                self.message = "扫货已结束".into();
                self.rules = Value::Null;
                self.plan = Instant::now()
            }
            self.run = Value::Null;
            return Ok(());
        }
        let id = r["id"]
            .as_str()
            .filter(|s| account::identifier(s))
            .ok_or("无效的扫货编号")?;
        let seat = &r["participant"];
        let mut run = json!({"state":seat["state"],"message":seat["message"],"checked":0});
        for key in [
            "id",
            "status",
            "budget",
            "remaining",
            "ends_at",
            "started_by",
            "plan_version",
            "spent_here",
            "spent",
            "bought",
            "items",
            "started_at",
            "devices",
            "plan_stale",
        ] {
            run[key] = r[key].clone();
        }
        run["checked"] = list(&run["devices"])
            .iter()
            .filter_map(|d| d["checked"].as_u64())
            .fold(0u64, u64::saturating_add)
            .into();
        self.run = run;
        self.rules = rules(&r["plan"], &self.book);
        self.message.clear();
        if let Some(t) = buyer::current() {
            if t.sync_funds(r) {
                return Ok(());
            }
            buyer::remove();
            if t.run == id && seat["state"] == "active" {
                t.leave();
                self.run["state"] = "left".into();
                self.message = "授权已结束或规则变化，本机已停止购买".into();
                return Ok(());
            }
        }
        if seat["state"] == "invited" && buyer::available() {
            let local = &self.linked()?.device.id;
            if let Some(snapshot) = Invitation::scope(r, local) {
                if self.offered.as_deref() != Some(id) {
                    self.offered = Some(id.to_owned());
                    self.invitation = Some(Invitation {
                        nonce: account::random()?,
                        snapshot,
                        sent: false,
                        deadline: Instant::now() + Duration::from_secs(60),
                    });
                }
                if self
                    .invitation
                    .as_ref()
                    .is_some_and(|i| i.matches(r, &self.record.as_ref().unwrap().device.id))
                {
                    self.message = "等待本机确认".into();
                    return Ok(());
                }
            }
        }
        self.invitation = None;
        if matches!(seat["state"].as_str(), Some("invited" | "active")) {
            self.call(REFUSE, Some(json!({"run":id,"reason":REASON})))?;
            self.run["state"] = "refused".into();
        }
        Ok(())
    }
    fn exchange(&mut self, body: Value) -> Result<()> {
        let member_path = self.home.join("member.json");
        let member = if member_path.try_exists()? {
            Some(crate::identity::load(&member_path)?)
        } else {
            None
        };
        let r = Record::parse((self.send)(TOKEN, member.as_deref(), Some(body))?)?;
        r.save(&self.home)?;
        self.record = Some(r);
        self.refresh = Instant::now();
        self.plan = self.refresh;
        self.profile = self.refresh;
        self.report = heartbeat::Report::default();
        self.state_check = self.refresh;
        Ok(())
    }
    fn watch(&mut self, v: &Value) -> Result<Value> {
        let path = v["path"].as_str().unwrap_or_default();
        let get = v["get"] == true;
        let account = self.record.as_ref().map(|r| &r.account);
        if !get && v["csrf"] != self.csrf {
            return Err("invalid_request".into());
        }
        if get && matches!(path, "/api/v1/account" | "/api/v1/account?stats=0") {
            return Ok(
                json!({"mode":"collector","signed_in":true,"linked":account.is_some(),"csrf":self.csrf,"sync_scope":"watch","public_id":account.map(|a|&a.id),"nickname":account.map(|a|&a.nickname)}),
            );
        }
        if path == "/api/v1/device/login" {
            if get {
                return Ok(
                    json!({"pending":self.login.as_ref().is_some_and(Login::active),"csrf":self.csrf}),
                );
            }
            return self.command("login", &Value::Null);
        }
        let target = if get {
            crate::watch::owner(path)
        } else if path == "/api/v1/account/data" {
            v["body"]["account"].as_str()
        } else {
            None
        };
        let Some(id) = target.filter(|a| Some(*a) == account.map(|r| r.id.as_str())) else {
            return Ok(json!({"error":"login_required"}));
        };
        let body = if get {
            None
        } else {
            let ops = v["body"]["operations"]
                .as_array()
                .filter(|x| !x.is_empty() && x.len() <= 120)
                .ok_or("invalid_request")?;
            if ops.iter().any(|r| {
                !(r["kind"] == "watch"
                    || r["kind"] == "pref"
                        && r["key"].as_str().is_some_and(|k| k.starts_with("watch.")))
            }) {
                return Err("invalid_request".into());
            }
            Some(json!({"operations":ops}))
        };
        let result = match self.call(DATA, body) {
            Ok(d) => d,
            Err(_) if self.record.is_none() => return Ok(json!({"error":"login_required"})),
            Err(e) => return Err(e),
        };
        if let Some(code) = result["error"].as_str() {
            if crate::watch::error_status(code).is_some() {
                return Ok(json!({"error":code}));
            }
        }
        if result["account"]["id"] != id {
            return Ok(json!({"error":"login_required"}));
        }
        if !get {
            self.plan = Instant::now();
            self.refresh = Instant::now()
        }
        Ok(json!({"account":result["account"],"records":result["records"]}))
    }
    fn command(&mut self, name: &str, v: &Value) -> Result<Value> {
        match name {
            "watch" => return self.watch(v),
            "login" if self.record.is_none() => {
                self.cancel_import()?;
                let login = Login::new()?;
                login.open()?;
                self.login = Some(login);
                let mut status = self.status();
                status["opened"] = true.into();
                return Ok(status);
            }
            "logout" => {
                buyer::cancel();
                self.login = None;
                self.cancel_import()?;
                if self.record.is_none() {
                    return Ok(self.status());
                }
                let result = self.call(LOGOUT, Some(json!({})));
                let pending = result.is_err() && self.record.is_some();
                self.forget()?;
                // Signing out locally always completes, even when offline.
                // Never retry a logout using the next signed-in device.
                if pending {
                    let mut status = self.status();
                    status["revocation_confirmed"] = false.into();
                    return Ok(status);
                }
            }
            "devices" => {
                let answer = self.call(DEVICES, None)?;
                let mut devices = answer["devices"]
                    .as_array()
                    .ok_or("设备列表暂不可用")?
                    .clone();
                for d in &mut devices {
                    if d["id"] == self.linked()?.device.id {
                        d["state"]["sweep"]["executor"] = executor()
                    }
                }
                return Ok(json!({"devices":devices}));
            }
            "rename" => {
                let name = v["name"]
                    .as_str()
                    .filter(|s| account::device_name(s))
                    .ok_or("名称需为 1 到 40 个字")?
                    .trim();
                let a = self.call(RENAME, Some(json!({"name":name})))?;
                let r = self.record.as_mut().ok_or("已退出")?;
                if a["device"]["id"] != r.device.id || a["device"]["name"] != name {
                    return Err("设备信息已变化".into());
                }
                r.device.name = name.into();
                r.save(&self.home)?;
            }
            "start" | "confirmed_start" if self.run.is_null() => {
                let local = &self.linked()?.device.id;
                let body = start_body(v, local)?;
                let here = list(&body["devices"]).iter().any(|v| v == local);
                if here && (name != "confirmed_start" || buyer::current().is_some()) {
                    return Err("本机需要确认".into());
                }
                let budget = body["budget"].as_u64().ok_or("预算无效")?;
                if here {
                    self.reconcile()?;
                }
                let mut a = self.call(START, Some(body))?;
                if here {
                    let r = &a["run"];
                    let joined = buyer::Trade::join(r, self.linked()?, budget, self.send)
                        .and_then(|t| self.install_trade(t));
                    if let Err(e) = joined {
                        if r["started_by"] == self.linked()?.device.id
                            && r["id"].as_str().is_some_and(account::identifier)
                        {
                            let _ = self.call(STOP, Some(json!({"run":r["id"]})));
                        }
                        return Err(e);
                    }
                    a["run"]["participant"]["state"] = "active".into();
                }
                self.apply(&a)?;
                self.refresh = Instant::now();
            }
            "answer_invite" => {
                if !self
                    .invitation
                    .as_ref()
                    .is_some_and(|i| i.sent && v["nonce"] == i.nonce)
                {
                    return Err("扫货邀请已失效".into());
                }
                let i = self.invitation.take().unwrap();
                self.refresh = Instant::now();
                if v["accept"] != true {
                    self.call(
                        REFUSE,
                        Some(json!({"run":i.snapshot["run"],"reason":"本机未同意"})),
                    )?;
                    self.run["state"] = "refused".into();
                    self.message.clear();
                } else {
                    self.reconcile()?;
                    let mut a = self.call(SWEEP, None)?;
                    let r = &a["run"];
                    if !buyer::available()
                        || buyer::current().is_some()
                        || !i.matches(r, &self.linked()?.device.id)
                    {
                        return Err("扫货邀请已过期或规则已变化，本机未启动".into());
                    }
                    let trade = buyer::Trade::join_from(
                        r,
                        self.linked()?,
                        i.snapshot["budget"].as_u64().unwrap(),
                        i.snapshot["from"].as_str().unwrap(),
                        self.send,
                    )?;
                    self.install_trade(trade)?;
                    a["run"]["participant"]["state"] = "active".into();
                    self.apply(&a)?;
                }
            }
            "stop" => {
                self.invitation = None;
                buyer::cancel();
                if let Some(id) = self.run["id"].as_str() {
                    self.call(STOP, Some(json!({"run":id})))?;
                    self.apply(&json!({"run":null}))?;
                }
            }
            "status" => {}
            _ => return Err("操作不可用，请刷新后重试".into()),
        }
        Ok(self.status())
    }
    fn install_trade(&mut self, trade: buyer::Trade) -> Result<()> {
        // Navigation is constructed as soon as the worker publishes this
        // trade. Populate the initial 12-hour pass before that can happen.
        let initial = if trade.recent_only || trade.plan["scan"]["mode"] == "priority" {
            self.call(TARGETS, None).ok()
        } else {
            None
        };
        self.hints.begin(&trade, initial, Instant::now());
        if self.record.is_none() || !trade.valid() {
            trade.leave();
            return Err("扫货授权已失效，未开始跑店".into());
        }
        if trade.recent_only && !trade.targets.lock().unwrap().has_recent(crate::now()) {
            trade.leave();
            return Err("近期目标不可用或已过期，未开始跑店".into());
        }
        let trade = std::sync::Arc::new(trade);
        buyer::install(trade.clone()).inspect_err(|_| trade.leave())
    }
    fn poll(&mut self) -> Result<()> {
        if let Some(login) = self.login.take() {
            if !login.poll(|body| {
                // Only create an anonymous upload identity after the user
                // completed an explicit browser login with matching state.
                if !cfg!(test) && !self.home.join("member.json").try_exists()? {
                    crate::identity::register()?;
                }
                self.exchange(body)
            })? {
                self.login = Some(login);
            }
        }
        let now = Instant::now();
        self.retry_import(now)?;
        if self.record.is_none() {
            return Ok(());
        }
        if now >= self.state_check {
            self.state_check = now + Duration::from_millis(500);
            let mut body = limits();
            body["executor"] = executor();
            body["game"] = json!({"connected":crate::desktop::connected()});
            body["shared_sweep"] = true.into();
            body["recent_scan"] = true.into();
            let state = json!({"client_version":env!("CARGO_PKG_VERSION"),"sweep":body});
            if let Some(r) = &self.record {
                if self
                    .report
                    .tick(now, state, &r.token, self.send)
                    .is_err_and(|e| e.to_string() == "HTTP 401")
                {
                    self.forget()?;
                    return Err("登录已失效，请重新登录".into());
                }
            }
        }
        if let (Some(t), Some(r)) = (buyer::current(), &self.record) {
            if self.hints.tick(&t, &r.token, self.send, now).is_err() {
                self.forget()?;
                return Err("登录已失效，请重新登录".into());
            }
        }
        if now < self.refresh {
            return Ok(());
        }
        // A failure while fetching status must not postpone the next beat
        // beyond the local lease. Only a successful heartbeat can renew it.
        self.refresh = now + Duration::from_secs(if buyer::current().is_some() { 2 } else { 10 });
        if let Some(t) = buyer::current() {
            if let Err(error) = t.beat() {
                if t.valid() && retry_heartbeat(error.as_ref()) {
                    return Err(error);
                }
                buyer::remove();
                t.leave();
                self.recent = t.recent.lock().unwrap().clone();
                self.message = "本机已停止购买".into();
            }
        }
        if now >= self.profile && buyer::current().is_none() {
            let _ = self.reconcile();
            let mut info = self.call(ACCOUNT, None)?;
            info["token"] = self.linked()?.token.clone().into();
            let record = Record::parse(info)?;
            let old = self.linked()?;
            if record.device.id != old.device.id || record.account.id != old.account.id {
                return Err("设备或账号编号不匹配".into());
            }
            if record.device.name != old.device.name
                || record.account.nickname != old.account.nickname
            {
                record.save(&self.home)?;
            }
            self.record = Some(record);
            self.profile = now + Duration::from_secs(60);
        }
        let data = self.call(SWEEP, None)?;
        self.apply(&data)?;
        if self.run.is_null() && now >= self.plan {
            self.plan = now + Duration::from_secs(20);
            let data = self.call(PLAN, None)?;
            self.rules = rules(&data["plan"], &self.book);
        }
        if self.message == NOT_SYNCED {
            self.message.clear();
        }
        self.refresh = Instant::now() + Duration::from_secs(if self.run.is_null() { 5 } else { 2 });
        Ok(())
    }
}
fn retry_heartbeat(error: &(dyn std::error::Error + Send + Sync + 'static)) -> bool {
    error.is::<std::io::Error>()
        || error
            .to_string()
            .strip_prefix("HTTP ")
            .and_then(|s| s.parse::<u16>().ok())
            .is_some_and(|s| s == 429 || (500..600).contains(&s))
}
struct Request {
    id: u64,
    name: String,
    input: Value,
}
struct Bridge {
    tx: SyncSender<Request>,
    rx: Receiver<Value>,
}
thread_local! {static BRIDGE:RefCell<Option<Bridge>>=const{RefCell::new(None)};}
thread_local! {static STANDBY:std::cell::Cell<bool>=const{std::cell::Cell::new(false)};}
pub fn standby(on: bool) {
    STANDBY.set(on);
    // The replacement process owns the device. A rollback reloads its
    // current encrypted state on the next request, including any logout.
    if on {
        drop(BRIDGE.take());
        LOCAL_ID.set(None);
    }
}
impl Bridge {
    fn spawn() -> Result<Self> {
        let home = crate::home()?;
        let (tx, inbox) = mpsc::sync_channel::<Request>(12);
        let (reply, rx) = mpsc::sync_channel(16);
        std::thread::Builder::new()
            .name("device".into())
            .spawn(move || {
                let old = home.with_file_name("ClassicWorldMarket");
                let mut client = Client::new(home, api);
                if let Ok(c) = &mut client {
                    let _ = c.inherit(&old);
                }
                let mut grind = crate::grind_cloud::Worker::default();
                let mut events = crate::account_events::Events::default();
                loop {
                    let delay = if matches!(&client,Ok(c) if c.login.is_some()) {
                        100
                    } else {
                        500
                    };
                    match inbox.recv_timeout(Duration::from_millis(delay)) {
                        Ok(req) => {
                            if req.name == "logout" {
                                grind.tick(None);
                            }
                            let result = match &mut client {
                                Ok(c) => c.command(&req.name, &req.input),
                                Err(_) => Err("无法读取本机设备登录信息".into()),
                            };
                            let id = req.id;
                            let mut msg = match result {
                                Ok(data) => json!({"id":id,"data":data}),
                                Err(e) => json!({"id":id,"error":e.to_string()}),
                            };
                            if matches!(req.name.as_str(), "confirmed_start" | "answer_invite")
                                && msg["error"].is_null()
                                && buyer::current().is_some()
                            {
                                msg["launch"] = true.into()
                            }
                            if reply.send(msg).is_err() {
                                break;
                            }
                        }
                        Err(mpsc::RecvTimeoutError::Disconnected) => break,
                        Err(mpsc::RecvTimeoutError::Timeout) => {}
                    }
                    if let Ok(c) = &mut client {
                        if let Some(invite) = &mut c.invitation {
                            invite.notify(&reply)
                        }
                        if events.poll(c.record.as_ref().map(|r| r.token.as_str())) {
                            c.refresh = Instant::now();
                            c.plan = c.refresh;
                        }
                        if let Err(e) = c.poll() {
                            c.message = NOT_SYNCED.into();
                            if c.record.is_none() {
                                let _ = reply.try_send(json!({"notice":e.to_string()}));
                            }
                        }
                        grind.tick(c.record.as_ref().map(|r| r.account.id.as_str()));
                    }
                }
            })?;
        Ok(Self { tx, rx })
    }
}
thread_local! {static LOCAL_ID:RefCell<Option<String>>=const{RefCell::new(None)};}
pub unsafe fn dispatch(h: HWND, id: u64, req: &Value) -> bool {
    let Some(name) = req["name"].as_str() else {
        return false;
    };
    if req["method"] != "workspace"
        || !matches!(
            name,
            "login" | "logout" | "devices" | "rename" | "start" | "stop" | "status"
        )
    {
        return false;
    }
    if matches!(name, "stop" | "logout") {
        buyer::cancel();
    }
    let v = &req["value"];
    let here = LOCAL_ID.with_borrow(|key| {
        key.as_ref()
            .is_some_and(|k| list(&v["devices"]).iter().any(|id| id == k))
    });
    let mut op = name;
    if name == "start" {
        let budget = v["budget"].as_u64().unwrap_or_default();
        let mins = v["minutes"].as_u64().unwrap_or_default();
        let n = list(&v["devices"]).len();
        let msg = if here {
            if crate::ui::job().is_some() || crate::diagnostics::active() || !buyer::available() {
                crate::web::post(
                    false,
                    json!({"id":id,"error":"请先停止其他任务，并以管理员启动客户端"}),
                );
                return true;
            }
            op = "confirmed_start";
            format!("将按当前关注规则启动 {n} 台设备自动购买，共享预算 {budget} 金币，时长 {mins} 分钟。\n本机会自动移动、切换频道和购买。需 1920 × 1080 原生界面与新连接。请在启动后 5 秒内切至游戏。F9 终止本机，扫货页可停止整轮。确认允许消耗游戏金币？")
        } else {
            format!(
                "允许 {n} 台所选设备按关注规则自动购买？共享预算 {budget} 金币，时长 {mins} 分钟。"
            )
        };
        if MessageBoxW(
            h,
            crate::wide(&msg).as_ptr(),
            crate::wide("确认云端扫货").as_ptr(),
            MB_YESNO | MB_DEFBUTTON2 | MB_ICONWARNING,
        ) != IDYES
        {
            crate::web::post(false, json!({"id":id,"error":"已取消"}));
            return true;
        }
    }
    let result = enqueue(id, op, v.clone());
    if let Err(e) = result {
        crate::web::post(false, json!({"id":id,"error":e.to_string()}))
    }
    true
}
pub fn enqueue(id: u64, name: &str, input: Value) -> Result<()> {
    if STANDBY.get() {
        return Err("新版运行中".into());
    }
    BRIDGE.with_borrow_mut(|slot| -> Result<()> {
        if slot.is_none() {
            *slot = Some(Bridge::spawn()?)
        }
        slot.as_ref()
            .unwrap()
            .tx
            .try_send(Request {
                id,
                name: name.into(),
                input,
            })
            .map_err(|_| "云端服务繁忙，请稍后重试".into())
    })
}
pub unsafe fn drain(h: HWND) {
    // A native confirmation runs a nested window loop. Drop the thread-local
    // borrow before presenting it or completing a WebView request.
    let batch = BRIDGE.with_borrow(|slot| {
        slot.as_ref()
            .map(|b| b.rx.try_iter().take(16).collect::<Vec<_>>())
            .unwrap_or_default()
    });
    for msg in batch {
        if let Some(nonce) = msg["invitation"].as_str() {
            let source = if msg["web"] == true {
                "网页"
            } else {
                "其他设备"
            };
            let available = || {
                buyer::available() && crate::ui::job().is_none() && !crate::diagnostics::active()
            };
            let text=format!("同一账号的{source}邀请本机加入扫货，共 {} 种商品，共享预算 {} 金币。\n本机会自动移动、切换频道并按关注条件购买。需 1920 × 1080 原生界面与新连接。请在同意后 5 秒内切到游戏，F9 终止本机。\n仅本轮有效，允许消耗游戏金币吗？",msg["count"],msg["budget"]);
            let accept = available()
                && MessageBoxW(
                    h,
                    crate::wide(&text).as_ptr(),
                    crate::wide("确认本机加入扫货").as_ptr(),
                    MB_YESNO | MB_DEFBUTTON2 | MB_ICONWARNING,
                ) == IDYES
                && available();
            if enqueue(0, "answer_invite", json!({"nonce":nonce,"accept":accept})).is_err() {
                crate::desktop::notice("服务繁忙，未接受邀请")
            }
        } else if let Some(id) = msg["id"].as_u64().filter(|n| *n >= 1 << 62) {
            crate::watch::complete(id, &msg["data"])
        } else if let Some(s) = msg["notice"].as_str() {
            crate::desktop::notice(s)
        } else {
            if msg["data"]["revocation_confirmed"] == false {
                crate::desktop::notice("本机已退出，服务器撤销未确认，请在官网检查设备");
            }
            if msg["data"]["linked"].is_boolean() {
                LOCAL_ID.set(msg["data"]["device"]["id"].as_str().map(str::to_owned))
            }
            if msg["launch"] == true && buyer::current().is_some_and(|t| t.valid()) {
                crate::ui::action(h, 20);
                if crate::ui::job() != Some(20) {
                    buyer::cancel()
                }
            }
            if msg["id"] == 0 {
                if let Some(err) = msg["error"].as_str() {
                    crate::desktop::notice(err)
                }
            } else {
                crate::web::post(false, msg)
            }
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn account() -> Value {
        json!({"account":{"id":"account","nickname":"name"},"device":{"id":"local","name":"desktop"}})
    }
    fn fake(path: &str, bearer: Option<&str>, body: Option<Value>) -> Result<Value> {
        assert!(route(path, body.is_some()));
        let key = format!("cwd_{}", "a".repeat(43));
        let b = body.unwrap_or_default();
        if path == TOKEN {
            assert!(bearer.is_none());
            let mut a = account();
            a["token"] = key.into();
            return Ok(a);
        }
        assert_eq!(bearer, Some(key.as_str()));
        Ok(match path {
            DATA => {
                let mut v = account();
                v["records"] = json!([]);
                v
            }
            ACCOUNT => account(),
            STATE => {
                assert_eq!(b["sweep"]["executor"]["ready"], false);
                assert!(b["sweep"].get("holdings").is_none());
                json!({"ok":true})
            }
            SWEEP => json!({"run":null}),
            PLAN => json!({"plan":{"watches":[{"item_id":2000001,"groups":[{"id":"a","cap":3}]}]}}),
            START => {
                assert_eq!(b["devices"], json!(["other"]));
                assert_eq!(b["scan"]["mode"], "priority");
                json!({"run":{"id":"run1","status":"running","participant":{"state":"observing"},"devices":[{"checked":3}],"plan":{"watches":[]}}})
            }
            STOP => {
                assert_eq!(b, json!({"run":"run1"}));
                json!({})
            }
            RENAME => json!({"device":{"id":"local","name":b["name"]}}),
            DEVICES => json!({"devices":[{"id":"local","state":null}]}),
            LOGOUT => json!({"ok":true}),
            _ => panic!("unexpected route"),
        })
    }
    #[test]
    fn inherited_login_retries_only_until_user_cancels_or_server_refuses() -> Result<()> {
        let root = std::env::temp_dir().join(account::random()?);
        let old = root.join("old");
        std::fs::create_dir_all(&old)?;
        let config = json!({"endpoint":"https://mxd.ruit.me","token":"x".repeat(43),"member_id":"a".repeat(24)});
        std::fs::write(old.join("member.json"), serde_json::to_vec(&config)?)?;
        for case in ["reconnect", "restart", "cancel", "unauthorized", "changed"] {
            let dir = root.join(case);
            let mut c = Client::new(dir.clone(), |route, _, _| {
                assert_eq!(route, MIGRATE);
                Err("HTTP 503".into())
            })?;
            let start = Instant::now();
            c.inherit(&old)?;
            assert!(c.migration.is_some());
            assert!(c.record.is_none());
            c.send = |_, _, _| panic!("unexpected migration retry");
            c.retry_import(start + Duration::from_secs(5))?;
            if case == "cancel" {
                let status = c.command("logout", &Value::Null)?;
                assert_eq!(status["linked"], false);
            } else if case == "unauthorized" {
                c.send = |_, _, _| Err("HTTP 401".into());
                c.retry_import(Instant::now() + Duration::from_secs(11))?;
            } else if case == "changed" {
                let mut switched = config.clone();
                switched["token"] = "y".repeat(43).into();
                std::fs::write(dir.join("member.json"), serde_json::to_vec(&switched)?)?;
            }
            let success: Transport = |route, _, _| {
                assert_eq!(route, MIGRATE);
                fake(TOKEN, None, Some(json!({})))
            };
            if case == "reconnect" {
                c.send = success;
                c.retry_import(Instant::now() + Duration::from_secs(11))?;
                assert!(c.record.is_some());
            }
            drop(c);
            let transport: Transport = if case == "restart" {
                success
            } else {
                |_, _, _| panic!("unexpected migration on restart")
            };
            let mut c = Client::new(dir, transport)?;
            c.inherit(&old)?;
            assert!(c.migration.is_none());
            assert_eq!(c.record.is_some(), matches!(case, "reconnect" | "restart"));
        }
        std::fs::remove_dir_all(root)?;
        Ok(())
    }
    #[test]
    fn corrupt_local_record_allows_explicit_login_but_no_silent_import() -> Result<()> {
        let root = std::env::temp_dir().join(account::random()?);
        let current = root.join("current");
        let previous = root.join("old");
        std::fs::create_dir_all(&current)?;
        std::fs::create_dir_all(&previous)?;
        let file = current.join("device-token.bin");
        std::fs::write(&file, b"broken")?;
        let mut c = Client::new(current.clone(), |_, _, _| panic!("no automatic exchange"))?;
        assert_eq!(c.status()["linked"], false);
        assert!(c.inherit(&previous).is_err());
        assert_eq!(std::fs::read(&file)?, b"broken");
        c.send = fake;
        c.exchange(json!({}))?;
        assert_eq!(Record::read(&current)?.unwrap().account.id, "account");
        std::fs::remove_dir_all(root)?;
        Ok(())
    }
    #[test]
    fn offline_logout_still_clears_local_session_and_pending_login() -> Result<()> {
        let dir = std::env::temp_dir().join(account::random()?);
        let mut c = Client::new(dir.clone(), fake)?;
        c.login = Some(Login::new()?);
        c.send = |_, _, _| panic!("pending sign-in has no remote session");
        assert_eq!(c.command("logout", &Value::Null)?["login_pending"], false);
        c.send = fake;
        c.exchange(json!({}))?;
        c.send = |route, _, _| {
            assert_eq!(route, LOGOUT);
            Err("HTTP 503".into())
        };
        let status = c.command("logout", &Value::Null)?;
        assert_eq!(status["linked"], false);
        assert_eq!(status["revocation_confirmed"], false);
        assert!(Record::read(&dir)?.is_none());
        std::fs::remove_dir_all(dir)?;
        Ok(())
    }
    #[test]
    fn migrate_pre_device_account_only_once() -> Result<()> {
        let root = std::env::temp_dir().join(account::random()?);
        let old = root.join("old");
        let new = root.join("new");
        std::fs::create_dir_all(&old)?;
        let p = old.join("member.json");
        let config = json!({"endpoint":"https://mxd.ruit.me","token":"x".repeat(43),"member_id":"e".repeat(24)});
        std::fs::write(&p, serde_json::to_vec(&config)?)?;
        let mut c = Client::new(new.clone(), |path, member, b| {
            assert_eq!(path, MIGRATE);
            assert_eq!(member, Some("x".repeat(43).as_str()));
            assert_eq!(b, Some(json!({})));
            fake(TOKEN, None, Some(json!({})))
        })?;
        c.inherit(&old)?;
        assert_eq!(c.linked()?.account.id, "account");
        assert_eq!(crate::sync::read(&p)?, config);
        assert!(crate::sync::read(&new.join("member.json"))?
            .get("token")
            .is_none());
        c.forget()?;
        c.inherit(&old)?;
        assert!(c.record.is_none());
        std::fs::remove_dir_all(root)?;
        Ok(())
    }
    #[test]
    fn stale_watch_edits_reconcile_without_revoking_the_device() -> Result<()> {
        let dir = std::env::temp_dir().join(account::random()?);
        let mut c = Client::new(dir.clone(), fake)?;
        c.exchange(json!({}))?;
        let mut write = json!({"path":"/api/v1/account/data","get":false,"csrf":c.csrf,
            "body":{"account":"account","operations":[{"kind":"watch","key":"2000001","version":0}]}});
        c.send = |path, token, body| {
            assert_eq!(path, DATA);
            if let Some(b) = body {
                let message = if b["operations"][0]["key"] == "2000001" {
                    br#"{"error":"sync_conflict","extra":"private"}"#.as_slice()
                } else {
                    br#"{"error":"watch_limit"}"#.as_slice()
                };
                return Err(crate::sync::watch_conflict(message));
            }
            fake(path, token, None)
        };
        for (key, reason) in [("2000001", "sync_conflict"), ("2000002", "watch_limit")] {
            write["body"]["operations"][0]["key"] = key.into();
            let result = c.watch(&write)?;
            assert_eq!(result, json!({"error":reason}));
            assert_eq!(crate::watch::error_status(reason), Some(409));
            let fresh =
                c.watch(&json!({"get":true,"path":"/api/v1/account/data?account=account"}))?;
            assert_eq!(fresh["records"], json!([]));
            assert_eq!(c.status()["linked"], true);
        }
        c.forget()?;
        std::fs::remove_dir(dir)?;
        Ok(())
    }
    #[test]
    fn isolated_account_and_sweep() -> Result<()> {
        let dir =
            std::env::temp_dir().join(format!("ob-cloud-{}-{}", std::process::id(), crate::now()));
        let mut c = Client::new(dir.clone(), fake)?;
        assert_eq!(c.status()["linked"], false);
        assert_eq!(c.status()["login_pending"], false);
        c.login = Some(Login::new()?);
        assert_eq!(c.status()["login_pending"], true);
        c.login = None;
        assert_eq!(c.status()["login_pending"], false);
        c.exchange(json!({}))?;
        assert!(c.status().get("login_pending").is_none());
        c.message = NOT_SYNCED.into();
        c.poll()?;
        assert_eq!(c.status()["sweep"]["message"], "");
        let profile = c.watch(&json!({"get":true,"path":"/api/v1/account"}))?;
        assert_eq!(profile["public_id"], "account");
        let mut w = json!({"path":"/api/v1/account/data","get":false,"body":{"account":"account","operations":[{"kind":"watch","key":"1"}]}});
        assert!(c.watch(&w).is_err());
        w["csrf"] = profile["csrf"].clone();
        assert_eq!(c.watch(&w)?["records"], json!([]));
        w["body"]["operations"][0]["kind"] = "pref".into();
        assert!(c.watch(&w).is_err());
        w["body"]["account"] = "different".into();
        assert_eq!(c.watch(&w)?["error"], "login_required");
        assert_eq!(
            c.status()["sweep"]["rules"]["watches"][0]["groups"][0]["cap"],
            3
        );
        assert!(!c.status().to_string().contains("cwd_"));
        assert!(c.command("rename", &json!({"name":"\n"})).is_err());
        assert_eq!(
            c.command("rename", &json!({"name":" 新名称 "}))?["device"]["name"],
            "新名称"
        );
        assert_eq!(
            c.command("devices", &Value::Null)?["devices"][0]["state"]["sweep"]["executor"]
                ["ready"],
            false
        );
        let mut req = json!({"budget":10,"minutes":5,"devices":["other"]});
        assert_eq!(c.command("start", &req)?["sweep"]["run"]["checked"], 3);
        assert!(c.command("start", &req).is_err());
        assert!(c.command("stop", &Value::Null)?["sweep"]["run"].is_null());
        for ids in [json!([]), json!(["local"]), json!(["other", "other"])] {
            req["devices"] = ids;
            assert!(c.command("start", &req).is_err());
        }
        c.send = |_, _, _| Err("HTTP 401".into());
        assert!(c.command("devices", &Value::Null).is_err());
        assert_eq!(c.status()["linked"], false);
        assert!(Record::read(&dir)?.is_none());
        c.send = fake;
        c.exchange(json!({}))?;
        c.command("logout", &Value::Null)?;
        std::fs::remove_dir(dir)?;
        Ok(())
    }
    #[test]
    fn only_transport_rate_limit_and_server_errors_allow_another_beat() {
        for (message, allowed) in [
            ("HTTP 429", true),
            ("HTTP 500", true),
            ("HTTP 503", true),
            ("HTTP 401", false),
            ("HTTP 409", false),
            ("HTTP 403", false),
            ("HTTP 5000", false),
            ("服务响应无效", false),
        ] {
            let e: Box<dyn std::error::Error + Send + Sync> = message.into();
            assert_eq!(retry_heartbeat(e.as_ref()), allowed);
        }
        assert!(retry_heartbeat(&std::io::Error::from(
            std::io::ErrorKind::TimedOut
        )));
    }
    #[test]
    fn invitation_bound_to_local_confirmation() -> Result<()> {
        let r = json!({"id":"run1","participant":{"state":"invited"},"started_by":"web","ends_at":"2030-01-01T00:00:00Z","budget":350,"status":"running","plan_version":1,"plan_stale":false,
            "plan":{"scan":{"mode":"priority"},"watches":[{"item_id":2000001,"limit":4,"groups":[{"buy":true,"cap":5}]}]}});
        let mut i = Invitation {
            snapshot: Invitation::scope(&r, "local").unwrap(),
            sent: false,
            nonce: "nonce".into(),
            deadline: Instant::now() + Duration::from_secs(60),
        };
        let (tx, rx) = mpsc::sync_channel(2);
        i.notify(&tx);
        i.notify(&tx);
        assert_eq!(rx.try_iter().count(), 1);
        assert!(i.matches(&r, "local"));
        assert!(!i.matches(&r, "another"));
        for (path, val) in [
            ("/budget", json!(355)),
            ("/plan/watches/0/groups/0/cap", json!(6)),
            ("/id", json!("run2")),
            ("/plan_stale", json!(true)),
            ("/participant/state", json!("active")),
            ("/plan_version", json!(2)),
            ("/started_by", json!("local")),
        ] {
            let mut other = r.clone();
            *other.pointer_mut(path).unwrap() = val;
            assert!(!i.matches(&other, "local"));
        }
        i.deadline = Instant::now();
        assert!(!i.matches(&r, "local"));
        Ok(())
    }
    #[test]
    fn stale_price_is_marked() {
        let v = json!({"watches":[],"source_watches":[{"item_id":2000000,"groups":[{"id":"g","cap":200}]}],"unpriced":[{"item_id":2000000,"group_id":"g"}]});
        assert_eq!(
            rules(&v, &Book::default())["watches"][0]["groups"][0]["unpriced"],
            true
        );
        assert!(!route("/api/v1/device/sweep/reserve", false));
        assert!(!route("/api/v1/device/token?x", true));
        assert!(!route(DEBUG, false));
    }
}
