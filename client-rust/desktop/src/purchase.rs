//! Explicitly approved on this PC. A single attempt per physical listing.
//! Do not infer a receipt from a click, dialog disappearance, or stock change.
use super::{
    checkout::{Dialog, Reader},
    pixels, Action, Window,
};
use crate::{
    buyer::{self, Order, Trade},
    route::Feed,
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
struct Visit<'a> {
    feed: &'a Feed,
    epoch: u64,
    shops: u64,
    packet: Value,
    window: &'a Window,
}
impl Visit<'_> {
    fn read(&self, item: u32) -> Option<Position> {
        let r = self.feed.lock().ok()?;
        if r.fault
            || r.epoch != self.epoch
            || r.shops != self.shops
            || r.listing["observation_id"] != self.packet["observation_id"]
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
#[derive(PartialEq, Debug)]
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
pub(super) struct Purchaser<'a> {
    trade: &'a Trade,
    reader: Reader,
    seen: HashSet<String>,
    units: BTreeMap<u32, u64>,
    spent: u64,
    checked: u64,
    pages: HashSet<usize>,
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
        })
    }
    pub(super) fn visit(
        &mut self,
        window: &Window,
        feed: &Feed,
        shops: u64,
        epoch: u64,
        f: &Rgba,
    ) -> Result<bool> {
        if self.checked != shops {
            self.trade.checked.fetch_add(1, Ordering::Release);
            self.checked = shops;
            self.pages.clear();
        }
        let packet = feed.lock().unwrap().listing.clone();
        let fresh = packet["observed_at"]
            .as_f64()
            .is_some_and(|t| (0.0..=60.).contains(&(crate::now() - t)));
        let Some(items) = packet["items"].as_array().filter(|_| fresh) else {
            return Ok(false);
        };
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
        let candidates = items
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
                (!self.seen.contains(&key)).then_some((i, key, n, id))
            })
            .collect::<Vec<_>>();
        if candidates.is_empty() {
            return Ok(false);
        }
        let canvas = f.cut(CROP);
        let Some(page) = self.reader.read(&canvas.view(), &packet) else {
            return Ok(false);
        };
        let later = candidates
            .iter()
            .any(|(i, _, _, _)| *i >= page.offset + page.rows.len());
        let Some((index, key, qty, item)) = candidates.into_iter().find(|(i, _, _, _)| {
            i.checked_sub(page.offset)
                .and_then(|j| page.rows.get(j))
                .is_some_and(|r| r.0)
        }) else {
            if later
                && self.pages.len() < 12
                && self.pages.insert(page.offset)
                && self.trade.valid()
            {
                let current = feed.lock().unwrap();
                if current.epoch != epoch || current.listing != packet {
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
        };
        let Some(before) = v.read(item).filter(|b| b.money == page.balance) else {
            return Ok(false);
        };
        let qty = qty.min(
            before.money.saturating_sub(self.trade.limits.reserve_mesos)
                / row["price"].as_u64().ok_or("价格无效")?,
        );
        if qty == 0 {
            return Ok(false);
        }
        if self.seen.len() >= 50000 {
            return Err("扫货记录达到本机上限".into());
        }
        self.seen.insert(key.clone());
        let Some(o) = self.trade.reserve(&v.packet, &row, &key, qty)? else {
            return Ok(false);
        };
        let pending = self.trade.prepare(&o)?;
        let mut submitted = false;
        let result = self.attempt(&v, item, index, &o, &before, &mut submitted);
        let status = if result.is_ok() {
            "bought"
        } else if submitted {
            "unknown"
        } else {
            "not_bought"
        };
        let reason = if result.is_ok() {
            ""
        } else if submitted {
            "receipt_unverified"
        } else {
            "listing_unverified"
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
        result?;
        // Shop contents have changed. Require a new packet before considering another purchase.
        feed.lock().unwrap().listing = Value::Null;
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
    ) -> Result<()> {
        let mut stage = Stage::Select;
        let equipment = item / 1_000_000 == 1;
        let check = || -> Result<()> {
            if !self.trade.valid()
                || Instant::now() >= o.deadline
                || v.read(item).as_ref() != Some(before)
            {
                return Err("授权、店铺或余额已变化，停止购买".into());
            }
            v.window.check()
        };
        loop {
            if *submitted {
                if v.read(item).is_some_and(|after| receipt(before, &after, o)) {
                    return Ok(());
                }
                if Instant::now() >= o.deadline || !self.trade.valid() {
                    return Err("付款回执不完整，已停止，未重试".into());
                }
                sleep(Duration::from_millis(120));
                continue;
            }
            check()?;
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
            let action = step(&mut stage, dialog, selected, o, equipment);
            check()?;
            let click = |x, y| v.window.act(Action::Leave((x + 277, y + 156)));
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
                        v.window.act(Action::Key(key))?
                    }
                }
                Decision::Accept => click(735, 423)?,
                Decision::Confirm | Decision::Equipment => {
                    *submitted = true;
                    click(
                        735,
                        if action == Decision::Equipment {
                            411
                        } else {
                            421
                        },
                    )?
                }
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
