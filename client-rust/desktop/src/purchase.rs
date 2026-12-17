//! Explicitly approved on this PC. A single attempt per physical listing.
//! Do not infer a receipt from a click, dialog disappearance, or stock change.
use super::{
    checkout::{Dialog, Reader},
    pixels, Action, Point, Window,
};
use crate::{
    buyer::{self, Order, Trade},
    route::{Feed, Ticket, Track, Visitor},
    Result,
};
use market_core::reader::{Rgba, RgbaBuf};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, HashSet},
    sync::atomic::Ordering,
    thread::sleep,
    time::{Duration, Instant},
};
const CROP: [usize; 4] = [277, 156, 1643, 924];
#[derive(PartialEq, Debug)]
struct Position {
    revision: u64,
    money: u64,
    qty: Option<u64>,
}
fn position(bag: &Value, item: u32) -> Option<Position> {
    let cat = item / 1_000_000;
    let money = bag["mesos"].as_u64()?;
    let revision = bag["revision"].as_u64()?;
    let qty = if (2..=4).contains(&cat) && bag["categories"].as_array()?.iter().any(|x| x == cat) {
        let mut rows = bag["items"]
            .as_array()?
            .iter()
            .filter(|x| x["item_id"] == item);
        let n = if let Some(row) = rows.next() {
            row["quantity"].as_u64()?
        } else {
            0
        };
        if rows.next().is_some() {
            return None;
        }
        Some(n)
    } else if cat == 1 {
        bag["equipment"]
            .as_array()
            .map(|rows| rows.iter().filter(|r| r["item_id"] == item).count() as u64)
    } else {
        return None;
    };
    qty?;
    Some(Position {
        money,
        revision,
        qty,
    })
}
fn receipt(a: &Position, b: &Position, o: &Order) -> bool {
    b.revision > a.revision
        && a.money.checked_sub(b.money) == Some(o.total)
        && match (a.qty, b.qty) {
            (Some(x), Some(y)) => y.checked_sub(x) == Some(o.units),
            _ => false,
        }
}
// A sold-out visitor shop may close before the inventory update. The parser
// clears the listing in this case; a missing listing alone proves nothing.
// This path is usable *only* after payment, never to authorize another input.
fn closed_receipt(
    track: &Track,
    ticket: Ticket,
    packet: &Value,
    item: u32,
    before: &Position,
    order: &Order,
) -> bool {
    track.connected
        && track.listening
        && track.listing.is_null()
        && track
            .last
            .is_some_and(|at| at.elapsed() <= Duration::from_secs(5))
        && at_place(packet, track.place)
        && matches!(track.visitor(ticket), Ok(Some(Visitor::Closed)))
        && position(&track.bag, item).is_some_and(|after| receipt(before, &after, order))
}
fn twice_clear(count: &mut u8, clear: bool) -> bool {
    *count = if clear { count.saturating_add(1) } else { 0 };
    *count >= 2
}
struct Visit<'a> {
    feed: &'a Feed,
    epoch: u64,
    shops: u64,
    packet: Value,
    window: &'a Window,
    visitor: Option<Ticket>,
    vision: &'a super::Vision,
}
impl Visit<'_> {
    fn sold_out(&self, item: u32, before: &Position, order: &Order) -> Result<bool> {
        let Some(ticket) = self.visitor else {
            return Ok(false);
        };
        let confirmed = || {
            self.feed
                .lock()
                .is_ok_and(|r| closed_receipt(&r, ticket, &self.packet, item, before, order))
        };
        if !confirmed() {
            return Ok(false);
        }
        self.window.check()?;
        let (data, w, h) = pixels(self.window.hwnd)?;
        if (w, h) != (1920, 1080) {
            return Ok(false);
        }
        let frame = Rgba::new(&data, w, h)?;
        Ok(self.vision.owner.locate(&frame).is_empty()
            && self.vision.leave.locate(&frame).is_empty()
            && confirmed())
    }
    fn read(&self, item: u32) -> Option<Position> {
        let r = self.feed.lock().ok()?;
        if r.fault
            || !r.listening
            || !r.connected
            || r.epoch != self.epoch
            || r.shops != self.shops
            || r.listing != self.packet
            || !at_place(&self.packet, r.place)
            || r.last?.elapsed() > Duration::from_secs(5)
        {
            return None;
        }
        position(&r.bag, item)
    }
    fn frame(&self) -> Result<RgbaBuf> {
        self.window.check()?;
        let (pixels, w, h) = pixels(self.window.hwnd)?;
        if (w, h) != (1920, 1080) {
            return Err("客户区变化".into());
        }
        Ok(Rgba::new(&pixels, w, h)?.cut(CROP))
    }
}
#[derive(Clone, Copy, PartialEq, Debug)]
enum Stage {
    Select,
    Selected,
    Waiting,
    Typed,
    Total,
    Submitted,
}
#[derive(Debug, PartialEq)]
enum Paid {
    InShop,
    AutoClosed,
}
fn remaining_after_purchase(
    result: Result<Paid>,
    candidates: Vec<(usize, String, u64, u32)>,
    index: usize,
    seen: &HashSet<String>,
) -> Result<HashSet<String>> {
    // An automatic close after a verified payment is not evidence that
    // *other* matching rows sold out. A fresh visit must verify them again.
    result?;
    Ok(candidates
        .into_iter()
        .filter(|(i, k, _, _)| *i > index && !seen.contains(k))
        .map(|(_, k, _, _)| k)
        .collect())
}
#[derive(Clone, Copy, PartialEq, Debug)]
enum Decision {
    Wait,
    Select,
    Buy,
    Type,
    Accept,
    Confirm,
    Equipment,
    Reject,
}
fn before_press(
    expected: (Decision, usize),
    actual: (Decision, usize),
    submitted: &mut bool,
    verify: impl FnOnce() -> Result<()>,
) -> Result<()> {
    if *submitted || expected != actual {
        return Err("购买界面已变化，停止购买".into());
    }
    let payment = match expected.0 {
        Decision::Select | Decision::Buy | Decision::Accept => false,
        Decision::Confirm | Decision::Equipment => true,
        _ => return Err("购买步骤无效".into()),
    };
    verify()?;
    // From here on even a failed OS call may have sent the press. Unknown
    // results must stop the run and can only be settled, never retried.
    if payment {
        *submitted = true;
    }
    Ok(())
}
fn step(
    stage: &mut Stage,
    dialog: Option<Dialog>,
    selected: bool,
    o: &Order,
    equipment: bool,
) -> Decision {
    use Decision::*;
    match (*stage, dialog) {
        (Stage::Select, None) => {
            *stage = Stage::Selected;
            Select
        }
        (Stage::Selected, None) if selected => {
            *stage = Stage::Waiting;
            Buy
        }
        (Stage::Selected | Stage::Waiting, None) => Wait,
        (Stage::Waiting, Some(Dialog::Quantity(n))) if !equipment => {
            if n == Some(o.units) {
                *stage = Stage::Total;
                Accept
            } else {
                *stage = Stage::Typed;
                Type
            }
        }
        (Stage::Typed, Some(Dialog::Quantity(n))) => {
            if n == Some(o.units) {
                *stage = Stage::Total;
                Accept
            } else {
                Wait
            }
        }
        (Stage::Total, Some(Dialog::Quantity(_))) => Wait,
        (Stage::Waiting, Some(Dialog::Equipment)) if equipment && o.qty == 1 && o.units == 1 => {
            *stage = Stage::Submitted;
            Equipment
        }
        (s, Some(Dialog::Confirm(n)))
            if (s == Stage::Total || s == Stage::Waiting && equipment) && n == Some(o.total) =>
        {
            *stage = Stage::Submitted;
            Confirm
        }
        (Stage::Submitted, _) => Wait,
        _ => Reject,
    }
}
const MAX_VISIT_PURCHASES: u8 = 8;
fn affordable(row: &Value, qty: u64, balance: u64, reserve: u64) -> u64 {
    let Some(price) = row["price"].as_u64().filter(|p| *p > 0) else {
        return 0;
    };
    qty.min(balance.saturating_sub(reserve) / price)
}
fn at_place(packet: &Value, place: Option<(u8, u8)>) -> bool {
    place.is_some_and(|(ch, room)| {
        (1..=40).contains(&ch)
            && (1..=20).contains(&room)
            && packet["location"]["room"] == room
            && packet["location"]["channel"] == ch
    })
}

// Only a settled, verified purchase may create this handoff. A fresh local
// observation authorizes *consideration* of the untouched rows, never payment.
struct Revisit {
    previous: Value,
    epoch: u64,
    shops: u64,
    point: Point,
    remaining: HashSet<String>,
    bought: u8,
    clear: u8,
    misses: u8,
}
impl Revisit {
    fn permits(&self, packet: &Value, epoch: u64, shops: u64, point: Point) -> bool {
        self.clear >= 2
            && self.bought < MAX_VISIT_PURCHASES
            && self.epoch == epoch
            && self.shops.checked_add(1) == Some(shops)
            && self.near(point)
            && packet["observation_id"] != self.previous["observation_id"]
            && packet["observed_at"]
                .as_f64()
                .zip(self.previous["observed_at"].as_f64())
                .is_some_and(|(new, old)| new > old)
            && ["shop_id", "owner", "location", "title"]
                .iter()
                .all(|k| packet[*k] == self.previous[*k])
    }
    fn near(&self, point: Point) -> bool {
        self.point.0.abs_diff(point.0) <= 3 && self.point.1.abs_diff(point.1) <= 4
    }
    fn narrow(&mut self, stalls: &mut Vec<Point>) -> bool {
        stalls.retain(|&p| self.near(p));
        if stalls.len() == 1 {
            self.misses = 0;
            return true;
        }
        stalls.clear();
        self.misses += 1;
        false
    }
}

pub(super) struct Purchaser<'a> {
    trade: &'a Trade,
    reader: Reader,
    seen: HashSet<String>,
    units: BTreeMap<u32, u64>,
    spent: u64,
    checked: u64,
    pages: HashSet<usize>,
    revisit: Option<Revisit>,
}
impl<'a> Purchaser<'a> {
    pub(super) fn new(trade: &'a Trade) -> Result<Self> {
        Ok(Self {
            trade,
            reader: Reader::new()?,
            seen: HashSet::new(),
            units: BTreeMap::new(),
            spent: 0,
            checked: 0,
            pages: HashSet::new(),
            revisit: None,
        })
    }
    pub(super) fn pending(&self) -> bool {
        self.revisit.is_some()
    }
    fn observed_shop(&mut self, shops: u64) {
        if self.checked != shops {
            // An additional receipt for a verified reopening has fresh
            // pages, but still belongs to the same checked stall.
            if self.revisit.is_none() {
                self.trade.checked.fetch_add(1, Ordering::Release);
            }
            self.checked = shops;
            self.pages.clear();
        }
    }
    /// A completed order may close the visitor window automatically.
    /// Wait for two clear frames; never repeat an input for the old listing.
    pub(super) fn after_purchase(
        &mut self,
        plan: &mut super::Plan,
        v: &super::View,
    ) -> Result<bool> {
        let Some(ticket) = &mut self.revisit else {
            return Ok(false);
        };
        if ticket.clear >= 2 {
            return Ok(false);
        }
        if v.menu || v.channel.is_some() {
            return Err("购买后界面发生变化，已停止扫货".into());
        }
        if v.shop || v.leave.is_some() {
            ticket.clear = 0;
            return Ok(!v.shop);
        }
        ticket.clear += 1;
        if ticket.clear == 2 {
            plan.phase = super::Phase::Search;
            plan.candidate = None;
            plan.quiet = 0;
            if ticket.remaining.is_empty()
                || ticket.bought >= MAX_VISIT_PURCHASES
                || !self.trade.valid()
            {
                plan.seen.push(ticket.point);
                self.revisit = None;
            }
        }
        Ok(true)
    }
    /// Only re-open the original target through the ordinary two-pass
    /// detection and pre-click verification. Never redirect to a neighbour.
    pub(super) fn restrict_search(
        &mut self,
        plan: &mut super::Plan,
        stalls: &mut Vec<Point>,
    ) -> bool {
        let Some(ticket) = &mut self.revisit else {
            return false;
        };
        if ticket.narrow(stalls) {
            return false;
        }
        plan.candidate = None;
        plan.quiet = 0;
        if ticket.misses >= 3 {
            plan.seen.push(ticket.point);
            self.revisit = None;
        }
        true
    }
    pub(super) fn closed_without_purchase(&mut self) {
        self.revisit = None;
    }
    pub(super) fn visit(
        &mut self,
        window: &Window,
        feed: &Feed,
        shops: u64,
        epoch: u64,
        (f, vision): (&Rgba, &super::Vision),
        point: Point,
    ) -> Result<bool> {
        if !self.trade.valid() || self.revisit.as_ref().is_some_and(|r| r.clear < 2) {
            return Ok(false);
        }
        let (packet, visitor) = {
            let r = feed.lock().unwrap();
            if r.fault
                || !r.listening
                || !r.connected
                || r.epoch != epoch
                || r.shops != shops
                || !at_place(&r.listing, r.place)
            {
                return Ok(false);
            }
            (r.listing.clone(), r.open_visitor())
        };
        if packet["complete"] != true
            || packet["shop_id"].as_u64().is_none()
            || packet["observation_id"].as_str().is_none_or(str::is_empty)
            || packet["owner"]["character_id"].as_u64().is_none()
            || packet["owner"]["name"].as_str().is_none_or(str::is_empty)
            || self
                .revisit
                .as_ref()
                .is_some_and(|r| !r.permits(&packet, epoch, shops, point))
        {
            return Ok(false);
        }
        let fresh = packet["observed_at"]
            .as_f64()
            .is_some_and(|t| (0.0..=60.).contains(&(crate::now() - t)));
        let Some(items) = packet["items"].as_array().filter(|_| fresh) else {
            return Ok(false);
        };
        self.observed_shop(shops);
        if self.trade.recent_only
            && !self
                .trade
                .targets
                .lock()
                .unwrap()
                .includes(&packet, crate::now())
        {
            return Ok(false);
        }
        let funds = self.trade.funds(self.spent);
        let mut candidates = items
            .iter()
            .enumerate()
            .filter_map(|(i, row)| {
                let id = u32::try_from(row["item_id"].as_u64()?).ok()?;
                // Cash confirmation can itself charge. It is not a reversible quantity dialog.
                if !(1..=4).contains(&(id / 1_000_000)) {
                    return None;
                }
                let n = buyer::in_shop(
                    &self.trade.plan,
                    items,
                    row,
                    funds,
                    self.units.get(&id).copied().unwrap_or_default(),
                )?;
                let key = buyer::key(&packet, row);
                (!self.seen.contains(&key)
                    && self
                        .revisit
                        .as_ref()
                        .is_none_or(|r| r.remaining.contains(&key)))
                .then_some((i, key, n, id))
            })
            .collect::<Vec<_>>();
        if candidates.is_empty() {
            return Ok(false);
        }
        let canvas = f.cut(CROP);
        let Some(page) = self.reader.read(&canvas.view(), &packet) else {
            return Ok(false);
        };
        // A matching first row can be over the character's available
        // balance even when the run still has funds. Keep checking later
        // rows on this page and beyond. The packet balance must still
        // agree with the screen before requesting a reservation.
        candidates.retain_mut(|(i, _, qty, _)| {
            *qty = affordable(
                &items[*i],
                *qty,
                page.balance,
                self.trade.limits.reserve_mesos,
            );
            *qty > 0
        });
        let later = candidates
            .iter()
            .any(|(i, _, _, _)| *i >= page.offset + page.rows.len());
        let Some((index, key, qty, item)) = candidates
            .iter()
            .find(|(i, _, _, _)| {
                i.checked_sub(page.offset)
                    .and_then(|j| page.rows.get(j))
                    .is_some_and(|r| r.0)
            })
            .cloned()
        else {
            if later
                && self.pages.len() < 12
                && self.pages.insert(page.offset)
                && self.trade.valid()
            {
                let current = feed.lock().unwrap();
                if current.fault
                    || !current.listening
                    || !current.connected
                    || current.epoch != epoch
                    || current.listing != packet
                {
                    return Ok(false);
                }
                drop(current);
                window.act(Action::Scroll((277 + 540, 156 + 420)))?;
                sleep(Duration::from_millis(300));
                return Ok(true);
            }
            return Ok(false);
        };
        let row = items[index].clone();
        let v = Visit {
            feed,
            window,
            epoch,
            shops,
            packet,
            visitor,
            vision,
        };
        let Some(before) = v.read(item).filter(|b| b.money == page.balance) else {
            return Ok(false);
        };
        if affordable(&row, qty, before.money, self.trade.limits.reserve_mesos) != qty {
            return Ok(false);
        }
        if self.seen.len() >= 50000 {
            return Err("扫货记录达到本机上限".into());
        }
        self.seen.insert(key.clone());
        let Some(o) = self.trade.reserve(&v.packet, &row, &key, qty)? else {
            // No grant and no input. Keep this slot in seen and scan a new
            // frame for other eligible rows; never resubmit this listing.
            return Ok(candidates.iter().any(|(_, k, _, _)| !self.seen.contains(k)));
        };
        let pending = self.trade.prepare(&o)?;
        if !self.trade.valid()
            || o.deadline.saturating_duration_since(Instant::now()) < Duration::from_secs(1)
        {
            let reason = if self.trade.valid() {
                "timeout"
            } else {
                "stopped"
            };
            self.trade.settle(pending, "not_bought", reason)?;
            return Err("授权已过期或订单剩余时间不足，未提交购买".into());
        }
        let mut submitted = false;
        let result = self.attempt(&v, item, index, &o, &before, &mut submitted);
        let status = if result.is_ok() {
            "bought"
        } else if submitted {
            "unknown"
        } else {
            "not_bought"
        };
        let reason = match &result {
            Ok(Paid::InShop) => "",
            Ok(Paid::AutoClosed) => "shop_closed",
            Err(_) if submitted => "receipt_unverified",
            Err(_) => "listing_unverified",
        };
        if submitted {
            self.spent += o.total;
            *self.units.entry(item).or_default() += o.units;
        }
        {
            let mut recent = self.trade.recent.lock().unwrap();
            recent.push_front(json!({"name":self.reader.name(item),"item_id":item,"status":status,"quantity":if result.is_ok(){o.qty}else{0},"units":if result.is_ok(){o.units}else{0},"price":row["price"],"spent":if result.is_ok(){o.total}else{0},"at":crate::now(),"reason":reason,"room":v.packet["location"]["room"],"channel":v.packet["location"]["channel"],"owner":v.packet["owner"]["name"]}));
            recent.truncate(20)
        }
        self.trade.settle(pending, status, reason)?;
        let remaining = remaining_after_purchase(result, candidates, index, &self.seen)?;
        // Never overwrite a concurrently received listing. Re-evaluate the
        // remaining rows against the new packet, limits and budget on re-entry.
        let bought = self.revisit.as_ref().map_or(1, |r| r.bought + 1);
        self.revisit = Some(Revisit {
            previous: v.packet,
            epoch,
            shops,
            point,
            remaining,
            bought,
            clear: 0,
            misses: 0,
        });
        Ok(true)
    }
    fn attempt(
        &self,
        v: &Visit,
        item: u32,
        index: usize,
        o: &Order,
        before: &Position,
        submitted: &mut bool,
    ) -> Result<Paid> {
        let mut stage = Stage::Select;
        let mut closed = 0;
        let equipment = item / 1_000_000 == 1;
        let check = || -> Result<()> {
            if !self.trade.valid()
                || Instant::now() >= o.deadline
                || o.total > self.trade.limits.order(self.trade.budget, self.spent)
                || o.total > before.money.saturating_sub(self.trade.limits.reserve_mesos)
                || v.read(item).as_ref() != Some(before)
            {
                return Err("授权、店铺或余额已变化，停止购买".into());
            }
            v.window.check()
        };
        let observe = |stage: &mut Stage| -> Result<(Decision, usize)> {
            let bytes = v.frame()?;
            let frame = bytes.view();
            let dialog = self.reader.prompt(&frame);
            let mut screen = 0;
            let mut selected = false;
            if dialog.is_none() && matches!(stage, Stage::Select | Stage::Selected) {
                let p = self
                    .reader
                    .read(&frame, &v.packet)
                    .filter(|p| p.balance == before.money)
                    .ok_or("店铺信息已变化")?;
                screen = index.checked_sub(p.offset).ok_or("商品行已变化")?;
                let row = p.rows.get(screen).filter(|r| r.0).ok_or("当前行不可购买")?;
                selected = row.1;
            }
            Ok((step(stage, dialog, selected, o, equipment), screen))
        };
        loop {
            if *submitted {
                if v.read(item).is_some_and(|after| receipt(before, &after, o)) {
                    return Ok(Paid::InShop);
                }
                if twice_clear(&mut closed, v.sold_out(item, before, o)?) {
                    return Ok(Paid::AutoClosed);
                }
                if Instant::now() >= o.deadline || !self.trade.valid() {
                    return Err("付款回执不完整，已停止，未重试".into());
                }
                sleep(Duration::from_millis(120));
                continue;
            }
            check()?;
            let mut previous = stage;
            let (action, screen) = observe(&mut stage)?;
            check()?;
            let mut click = |x: i32, y: i32| {
                let (x, y) = (x + 277, y + 156);
                if !v.window.buying
                    || v.window.target.is_none()
                    || v.window.size != super::FULL
                    || !(1..super::FULL.0 - 1).contains(&x)
                    || !(1..super::FULL.1 - 1).contains(&y)
                {
                    return Err("购买窗口或坐标无效".into());
                }
                v.window
                    .click_shop_checked(Action::Leave((x, y)), x, y, || {
                        before_press((action, screen), observe(&mut previous)?, submitted, || {
                            check()?;
                            v.window.verify_pointer((x, y))?;
                            if Instant::now() >= o.deadline || !self.trade.valid() {
                                return Err("购买授权已结束".into());
                            }
                            Ok(())
                        })
                    })
            };
            match action {
                Decision::Select => click(535, 321 + 40 * screen as i32)?,
                Decision::Buy => click(604, 252)?,
                Decision::Type => {
                    // Input goes only to this HWND. Re-read the exact units before accepting.
                    for key in std::iter::repeat_n(8u16, 4)
                        .chain(o.units.to_string().bytes().map(u16::from))
                    {
                        check()?;
                        if !matches!(
                            self.reader.prompt(&v.frame()?.view()),
                            Some(Dialog::Quantity(_))
                        ) {
                            return Err("数量框已消失".into());
                        }
                        check()?;
                        v.window.act(Action::Key(key))?
                    }
                }
                Decision::Accept => click(735, 423)?,
                Decision::Confirm | Decision::Equipment => click(
                    735,
                    if action == Decision::Equipment {
                        411
                    } else {
                        421
                    },
                )?,
                Decision::Reject => return Err("购买界面、数量或总价无法确认，停止扫货".into()),
                Decision::Wait => {}
            }
            sleep(Duration::from_millis(120));
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn ticket() -> Revisit {
        let p = json!({"shop_id":12,"owner":{"name":"A","character_id":123},"title":"Store",
            "location":{"channel":3,"room":4},"observation_id":"first","observed_at":1.,
            "items":[{"category":2,"slot":3,"item_id":2000001,"stock":5,"bundle":1,"price":10}]});
        Revisit {
            remaining: HashSet::from([buyer::key(&p, &p["items"][0])]),
            previous: p,
            point: (500, 200),
            shops: 7,
            epoch: 8,
            bought: 1,
            clear: 0,
            misses: 0,
        }
    }
    #[test]
    fn available_balance_skips_unaffordable_rows_and_never_expands_a_grant() {
        let rows = json!([{"price":101},{"price":50},{"price":1},{"price":0},{}]);
        let selected: Vec<_> = rows
            .as_array()
            .unwrap()
            .iter()
            .enumerate()
            .filter_map(|(idx, row)| {
                let n = affordable(row, 5, 150, 50);
                (n > 0).then_some((idx, n))
            })
            .collect();
        assert_eq!(selected, [(1, 2), (2, 5)]);
        assert_eq!(affordable(&rows[1], 1, 150, 50), 1);
        assert_eq!(affordable(&rows[2], 5, 5, 10), 0);
    }
    #[test]
    fn reentry_requires_same_stall_new_receipt_and_unattempted_rows() {
        let mut r = ticket();
        let mut p = r.previous.clone();
        let point = r.point;
        p["observation_id"] = "second".into();
        p["observed_at"] = 2.into();
        assert!(!r.permits(&p, 8, 8, point));
        r.clear = 2;
        assert!(r.permits(&p, 8, 8, point));
        assert!(at_place(&p, Some((3, 4))));
        assert!(!at_place(&p, Some((3, 5))));
        assert!(!r.permits(&r.previous, 8, 8, point));
        assert!(!r.permits(&p, 9, 8, point));
        assert!(!r.permits(&p, 8, 9, point));
        assert!(!r.permits(&p, 8, 8, (520, 200)));
        for field in ["shop_id", "owner", "location", "title"] {
            let mut other = p.clone();
            other[field] = Value::Null;
            assert!(!r.permits(&other, 8, 8, point));
        }
        let plan =
            json!({"watches":[{"item_id":2000001,"limit":4,"groups":[{"buy":true,"cap":10}]}]});
        let remaining = |v: &Value, spent: u64| {
            let row = &v["items"][0];
            if !r.remaining.contains(&buyer::key(v, row)) {
                return None;
            }
            buyer::in_shop(&plan, v["items"].as_array().unwrap(), row, 100, spent)
        };
        assert_eq!(remaining(&p, 1), Some(3));
        p["items"][0]["stock"] = 1.into();
        assert_eq!(remaining(&p, 1), Some(1));
        assert_eq!(remaining(&p, 4), None);
        p["items"][0]["stock"] = 0.into();
        assert_eq!(remaining(&p, 1), None);
        p["items"][0]["stock"] = 10.into();
        p["items"][0]["price"] = 9.into();
        assert_eq!(remaining(&p, 1), None);
        r.bought = 8;
        assert!(!r.permits(&p, 8, 8, point));
    }
    #[test]
    fn only_a_single_nearby_reopen_candidate_is_allowed() {
        let mut t = ticket();
        let mut matches = vec![(400, 220), (503, 201), (700, 320)];
        assert!(t.narrow(&mut matches));
        assert_eq!(matches, vec![(503, 201)]);
        assert!(!t.narrow(&mut vec![(400, 220)]));
        assert!(!t.narrow(&mut vec![(500, 200), (501, 200)]));
        assert!(!t.narrow(&mut vec![]));
        assert_eq!(t.misses, 3);
    }
    #[test]
    fn settled_purchase_waits_for_two_clear_frames_and_stops_at_the_cap() -> Result<()> {
        use super::super::{Phase, Plan, View};
        let account = crate::account::Record::parse(json!({
            "token":format!("cwd_{}","x".repeat(43)), "device":{"id":"local","name":"test"},
            "account":{"id":"abc","nickname":"test"}
        }))?;
        let plan = json!({"scan":{"mode":"priority"},"watches":[{"item_id":2000001,
            "limit":15,"groups":[{"id":"one","buy":true,"cap":50,"reminder":{"minStock":2}}]}]});
        let run = json!({"plan":plan,"plan_version":1,"plan_stale":false,"id":"run1",
            "participant":{"state":"invited"},"status":"running","started_by":"local",
            "budget":300,"remaining":300,"ends_at":"2030-01-01T00:00:00Z"});
        let t = Trade::join(&run, &account, 300, |_, _, _| {
            Ok(json!({"lease":"a".repeat(43),"expires_in":30}))
        })?;
        let mut purchaser = Purchaser::new(&t)?;
        purchaser.observed_shop(7);
        purchaser.observed_shop(7);
        purchaser.pages.insert(3);
        purchaser.revisit = Some(ticket());
        purchaser.observed_shop(8);
        assert_eq!(t.checked.load(Ordering::Acquire), 1);
        assert!(purchaser.pages.is_empty());
        purchaser.closed_without_purchase();
        purchaser.observed_shop(9);
        assert_eq!(t.checked.load(Ordering::Acquire), 2);
        for bought in [1, MAX_VISIT_PURCHASES] {
            let mut plan = Plan::new(false);
            let mut item = ticket();
            item.bought = bought;
            plan.phase = Phase::Reading(item.point);
            purchaser.revisit = Some(item);
            let clear = View::default();
            assert!(purchaser.after_purchase(&mut plan, &clear)?);
            assert!(plan.seen.is_empty());
            assert!(!purchaser.after_purchase(
                &mut plan,
                &View {
                    shop: true,
                    ..Default::default()
                }
            )?);
            assert!(purchaser.after_purchase(&mut plan, &clear)?);
            assert!(matches!(plan.phase, Phase::Reading(_)));
            assert!(purchaser.after_purchase(&mut plan, &clear)?);
            assert_eq!(plan.phase, Phase::Search);
            assert_eq!(purchaser.pending(), bought < MAX_VISIT_PURCHASES);
            assert_eq!(plan.seen.is_empty(), bought < MAX_VISIT_PURCHASES);
        }
        Ok(())
    }
    fn order() -> Order {
        Order {
            id: "test".into(),
            qty: 3,
            units: 6,
            total: 150,
            deadline: Instant::now(),
        }
    }
    #[test]
    fn state_machine_never_resubmits() {
        let o = order();
        let mut s = Stage::Select;
        for (dialog, picked, want) in [
            (None, false, Decision::Select),
            (None, false, Decision::Wait),
            (None, true, Decision::Buy),
            (Some(Dialog::Quantity(Some(2))), false, Decision::Type),
            (Some(Dialog::Quantity(Some(2))), false, Decision::Wait),
            (Some(Dialog::Quantity(Some(6))), false, Decision::Accept),
            (Some(Dialog::Confirm(Some(150))), false, Decision::Confirm),
            (Some(Dialog::Confirm(Some(150))), false, Decision::Wait),
        ] {
            assert_eq!(step(&mut s, dialog, picked, &o, false), want)
        }
        for d in [
            Dialog::Cash,
            Dialog::Confirm(None),
            Dialog::Confirm(Some(151)),
            Dialog::Blocked,
            Dialog::Equipment,
        ] {
            assert_eq!(
                step(&mut Stage::Total, Some(d), false, &o, false),
                Decision::Reject
            )
        }
    }
    #[test]
    fn final_press_requires_same_action_row_and_active_authorization() -> Result<()> {
        let mut submitted = false;
        for a in [Decision::Select, Decision::Buy, Decision::Accept] {
            before_press((a, 1), (a, 1), &mut submitted, || Ok(()))?;
            assert!(!submitted);
        }
        let expected = (Decision::Confirm, 0);
        for changed in [
            (Decision::Confirm, 1),
            (Decision::Reject, 0),
            (Decision::Equipment, 0),
        ] {
            assert!(before_press(expected, changed, &mut submitted, || Ok(())).is_err());
            assert!(!submitted);
        }
        for reason in ["timeout", "stopped", "disconnected"] {
            assert!(
                before_press(expected, expected, &mut submitted, || Err(reason.into())).is_err()
            );
            assert!(!submitted);
        }
        for a in [Decision::Confirm, Decision::Equipment] {
            let mut sent = false;
            before_press((a, 0), (a, 0), &mut sent, || Ok(()))?;
            assert!(sent);
            assert!(before_press((a, 0), (a, 0), &mut sent, || Ok(())).is_err());
            assert!(sent);
        }
        Ok(())
    }
    #[test]
    fn verified_auto_close_keeps_untried_later_rows_but_unknown_never_reopens() -> Result<()> {
        let candidates = vec![
            (0, "before".to_owned(), 1, 2000000),
            (1, "bought".to_owned(), 1, 2000001),
            (2, "next".to_owned(), 1, 2000002),
            (3, "attempted".to_owned(), 1, 2000003),
        ];
        let seen = HashSet::from(["bought".to_owned(), "attempted".to_owned()]);
        for paid in [Paid::InShop, Paid::AutoClosed] {
            assert_eq!(
                remaining_after_purchase(Ok(paid), candidates.clone(), 1, &seen)?,
                HashSet::from(["next".to_owned()])
            );
        }
        assert!(remaining_after_purchase(Err("unknown".into()), candidates, 1, &seen).is_err());
        Ok(())
    }
    #[test]
    fn sold_out_receipt_needs_same_visitor_inventory_and_two_clear_frames() {
        let mut t = Track::default();
        t.enter("buyer", Some((1, 80002002)), true);
        t.connected = true;
        t.listening = true;
        t.last = Some(Instant::now());
        let mut open = [0; 21];
        open[..3].copy_from_slice(&[0x7a, 5, 2]);
        open[18] = 1;
        open[20] = 65;
        t.shop_signal(&open);
        t.shops += 1;
        let packet =
            json!({"complete":true,"items":[{"slot":1}],"location":{"channel":1,"room":2}});
        t.listing = packet.clone();
        t.shop_signal(&[0x7b, 5, 0, 0, 0, 0, 1, 0]);
        let ticket = t.open_visitor().unwrap();
        let before = Position {
            revision: 1,
            money: 1000,
            qty: Some(1),
        };
        let paid = |t: &Track| closed_receipt(t, ticket, &packet, 2000000, &before, &order());
        t.bag = json!({"mesos":850,"revision":2,"categories":[2],"items":[{"item_id":2000000,"quantity":7}]});
        assert!(!paid(&t));
        t.shop_signal(&[0x7a, 5, 3, 0, 0, 0, 0, 0, 0, 0]);
        assert!(paid(&t));
        let mut count = 0;
        assert!(!twice_clear(&mut count, paid(&t)));
        assert!(!twice_clear(&mut count, false));
        assert!(!twice_clear(&mut count, paid(&t)));
        assert!(twice_clear(&mut count, paid(&t)));
        t.bag["items"][0]["quantity"] = 6.into();
        assert!(!paid(&t));
        t.bag["items"][0]["quantity"] = 7.into();
        t.bag["mesos"] = 849.into();
        assert!(!paid(&t));
        t.bag["mesos"] = 850.into();
        t.connected = false;
        assert!(!paid(&t));
        t.connected = true;
        assert!(paid(&t));
        t.receipt_gap();
        assert!(!paid(&t));
        t.enter("reconnected", Some((1, 80002002)), true);
        assert!(!paid(&t));
    }
    #[test]
    fn receipt_needs_exact_stock_and_debit() {
        let mut bag = json!({"mesos":300,"revision":5});
        assert!(position(&bag, 1002000).is_none());
        assert!(position(&bag, 5000001).is_none());
        bag["equipment"] = json!([]);
        assert_eq!(position(&bag, 1002000).unwrap().qty, Some(0));
        let o = order();
        let a = Position {
            revision: 1,
            money: 1000,
            qty: Some(1),
        };
        let mut b = Position {
            revision: 2,
            money: 850,
            qty: Some(7),
        };
        assert!(receipt(&a, &b, &o));
        b.qty = Some(6);
        assert!(!receipt(&a, &b, &o));
        b.qty = Some(7);
        b.revision = 1;
        assert!(!receipt(&a, &b, &o))
    }
}
