//! Executor tests against a scripted `MockBroker` (port of `tests/test_paper.py` plus venue-generic cases).

mod executor {
    use std::collections::{BTreeMap, HashMap};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    use anyhow::Result;
    use async_trait::async_trait;
    use chrono::{DateTime, Duration, NaiveDate, Utc};
    use kawanan_app::exec::store::{Batch, BatchState, IntentState, NewIntent};
    use kawanan_app::exec::*;
    use parking_lot::Mutex;
    use rust_decimal::Decimal;
    use uuid::Uuid;

    fn d(s: &str) -> Decimal {
        s.parse().unwrap()
    }

    fn ts(s: &str) -> DateTime<Utc> {
        s.parse().unwrap()
    }

    fn day(s: &str) -> NaiveDate {
        s.parse().unwrap()
    }

    #[derive(Clone)]
    enum Behavior {
        Fill,
        Reject,
        RejectHard(&'static str),
        Lose,
        LoseAfterFill,
        Partial(Decimal),
    }

    struct TestClock(Mutex<DateTime<Utc>>);
    impl Clock for TestClock {
        fn now(&self) -> DateTime<Utc> {
            *self.0.lock()
        }
    }

    struct TestCalendar {
        closed: AtomicBool,
    }
    impl MarketCalendar for TestCalendar {
        fn session_date(&self, now: DateTime<Utc>) -> NaiveDate {
            CryptoCalendar.session_date(now)
        }
        fn session(&self, now: DateTime<Utc>) -> SessionState {
            if self.closed.load(Ordering::SeqCst) {
                SessionState::Closed
            } else {
                CryptoCalendar.session(now)
            }
        }
        fn signal_session(&self, now: DateTime<Utc>) -> NaiveDate {
            CryptoCalendar.signal_session(now)
        }
    }

    struct State {
        equity: Decimal,
        cash: Decimal,
        baseline: Option<Decimal>,
        can_trade: bool,
        holdings: BTreeMap<String, Decimal>,
        orders: Vec<BrokerOrder>,
        fills: Vec<Fill>,
        posts: Vec<OrderRequest>,
        deletes: Vec<String>,
        external_orders: Vec<BrokerOrder>,
        bid: Decimal,
        ask: Decimal,
        gap: Option<(Decimal, Decimal)>,
        quote_age: i64,
        rules: InstrumentRules,
        env: Env,
        states_at_submit: Vec<IntentState>,
    }

    type BehaviorFn = Box<dyn Fn(&OrderRequest, usize) -> Behavior + Send + Sync>;

    struct MockBroker {
        s: Mutex<State>,
        behavior: Mutex<BehaviorFn>,
        clock: Arc<TestClock>,
        probe: Mutex<Option<(MemExecStore, Uuid, Uuid)>>,
    }

    impl MockBroker {
        fn fill_order(
            &self,
            s: &mut State,
            req: &OrderRequest,
            qty: Decimal,
            status: OrderStatus,
        ) -> BrokerOrder {
            let n = s.posts.len();
            let price = req.limit_price.unwrap_or(d("100"));
            let order = BrokerOrder {
                id: format!("order-{n}"),
                client_order_id: Some(req.client_order_id.clone()),
                symbol: req.symbol.clone(),
                side: req.side,
                qty: req.qty,
                filled_qty: qty,
                filled_avg_price: (!qty.is_zero()).then_some(price),
                status,
            };
            s.orders.push(order.clone());
            if !qty.is_zero() {
                *s.holdings.entry(req.symbol.clone()).or_default() += qty * req.side.sign();
                s.fills.push(Fill {
                    activity_id: format!("fill-{n}"),
                    order_id: order.id.clone(),
                    client_order_id: Some(req.client_order_id.clone()),
                    symbol: req.symbol.clone(),
                    side: req.side,
                    qty,
                    price,
                    fee_base: Decimal::ZERO,
                    ts: self.clock.now(),
                });
            }
            order
        }
    }

    #[async_trait]
    impl Broker for MockBroker {
        fn venue(&self) -> Venue {
            Venue::Paper
        }
        fn environment(&self) -> Env {
            self.s.lock().env
        }
        async fn account(&self) -> Result<AccountSnapshot> {
            let s = self.s.lock();
            Ok(AccountSnapshot {
                equity: s.equity,
                cash: s.cash,
                baseline_equity: s.baseline,
                currency: "USD".into(),
                can_trade: s.can_trade,
            })
        }
        async fn positions(&self) -> Result<Vec<Position>> {
            Ok(self
                .s
                .lock()
                .holdings
                .iter()
                .filter(|(_, q)| !q.is_zero())
                .map(|(k, q)| Position {
                    symbol: k.clone(),
                    qty: *q,
                    unrealized_pnl: None,
                })
                .collect())
        }
        async fn open_orders(&self, _: &[String]) -> Result<Vec<BrokerOrder>> {
            let s = self.s.lock();
            let working = |o: &&BrokerOrder| {
                matches!(
                    o.status,
                    OrderStatus::New | OrderStatus::Accepted | OrderStatus::PartiallyFilled
                )
            };
            Ok(s.external_orders
                .iter()
                .cloned()
                .chain(s.orders.iter().filter(working).cloned())
                .collect())
        }
        async fn order_by_client_id(
            &self,
            _: &str,
            cid: &str,
            _: Option<&str>,
        ) -> Result<Option<BrokerOrder>> {
            Ok(self
                .s
                .lock()
                .orders
                .iter()
                .find(|o| o.client_order_id.as_deref() == Some(cid))
                .cloned())
        }
        async fn submit(&self, req: &OrderRequest) -> Result<BrokerOrder, SubmitError> {
            let probe = self.probe.lock().clone();
            if let Some((store, user, acct)) = probe {
                let state = store
                    .intents(user, acct, None, false)
                    .await
                    .unwrap()
                    .into_iter()
                    .find(|i| i.client_order_id == req.client_order_id)
                    .map(|i| i.state);
                self.s.lock().states_at_submit.push(state.unwrap());
            }
            let n = self.s.lock().posts.len();
            let behavior = (self.behavior.lock())(req, n);
            let mut s = self.s.lock();
            s.posts.push(req.clone());
            match behavior {
                Behavior::Fill => Ok(self.fill_order(&mut s, req, req.qty, OrderStatus::Filled)),
                Behavior::Reject => {
                    Ok(self.fill_order(&mut s, req, Decimal::ZERO, OrderStatus::Rejected))
                }
                Behavior::RejectHard(code) => Err(SubmitError::Rejected(code.into())),
                Behavior::Lose => Err(SubmitError::Uncertain(
                    "sensitive exception text must not escape".into(),
                )),
                Behavior::LoseAfterFill => {
                    self.fill_order(&mut s, req, req.qty, OrderStatus::Filled);
                    Err(SubmitError::Uncertain("response lost".into()))
                }
                Behavior::Partial(q) => {
                    Ok(self.fill_order(&mut s, req, q, OrderStatus::PartiallyFilled))
                }
            }
        }
        async fn cancel(&self, _: &str, _: &str, id: &str) -> Result<(), CancelError> {
            let mut s = self.s.lock();
            s.deletes.push(id.into());
            for o in s.orders.iter_mut().filter(|o| o.id == id) {
                if matches!(
                    o.status,
                    OrderStatus::New | OrderStatus::Accepted | OrderStatus::PartiallyFilled
                ) {
                    o.status = OrderStatus::Canceled;
                }
            }
            Ok(())
        }
        async fn fills(&self, _: &[String], _: Option<DateTime<Utc>>) -> Result<Vec<Fill>> {
            Ok(self.s.lock().fills.clone())
        }
        async fn rules(&self, _: &str) -> Result<InstrumentRules> {
            Ok(self.s.lock().rules.clone())
        }
        async fn quote(&self, _: &str) -> Result<Quote> {
            let s = self.s.lock();
            let (bid, ask) = match (s.gap, s.posts.is_empty()) {
                (Some(g), false) => g,
                _ => (s.bid, s.ask),
            };
            Ok(Quote {
                bid,
                ask,
                last: ask,
                ts: self.clock.now() - Duration::seconds(s.quote_age),
            })
        }
    }

    struct TestPlans {
        stored: Mutex<HashMap<String, ExecPlan>>,
        weights: Mutex<BTreeMap<String, f64>>,
        symbols: Mutex<Vec<String>>,
        last_extra: Mutex<Vec<String>>,
    }

    #[async_trait]
    impl PlanSource for TestPlans {
        async fn stored(&self, id: &str) -> Result<Option<ExecPlan>> {
            Ok(self.stored.lock().get(id).cloned())
        }
        async fn targets(
            &self,
            _: &ExecPlan,
            _: DateTime<Utc>,
            _: NaiveDate,
            extra: &[String],
        ) -> Result<Targets> {
            *self.last_extra.lock() = extra.to_vec();
            Ok(Targets {
                weights: self.weights.lock().clone(),
                symbols: self.symbols.lock().clone(),
            })
        }
    }

    struct H {
        ctx: ExecCtx,
        broker: Arc<MockBroker>,
        store: MemExecStore,
        clock: Arc<TestClock>,
        plans: Arc<TestPlans>,
        cal: Arc<TestCalendar>,
        plan: ExecPlan,
    }

    fn plan(id: &str) -> ExecPlan {
        ExecPlan {
            id: id.into(),
            eligible: true,
            research_ok: true,
            is_cash: false,
            pairs: vec![],
            max_gross_exposure: 0.5,
            max_symbol_exposure: 0.1,
        }
    }

    fn crypto_rules() -> InstrumentRules {
        InstrumentRules {
            qty_step: Decimal::ONE,
            price_tick: PriceTick::None,
            min_notional: Decimal::ZERO,
            tradable: true,
            limit_orders: false,
        }
    }

    fn setup() -> H {
        let (user, account) = (Uuid::new_v4(), Uuid::new_v4());
        let clock = Arc::new(TestClock(Mutex::new(ts("2026-12-04T00:03:00Z"))));
        let broker = Arc::new(MockBroker {
            s: Mutex::new(State {
                equity: d("10000"),
                cash: d("10000"),
                baseline: Some(d("10000")),
                can_trade: true,
                holdings: BTreeMap::new(),
                orders: vec![],
                fills: vec![],
                posts: vec![],
                deletes: vec![],
                external_orders: vec![],
                bid: d("99"),
                ask: d("100"),
                gap: None,
                quote_age: 0,
                rules: crypto_rules(),
                env: Env::Paper,
                states_at_submit: vec![],
            }),
            behavior: Mutex::new(Box::new(|_, _| Behavior::Fill)),
            clock: clock.clone(),
            probe: Mutex::new(None),
        });
        let store = MemExecStore::new();
        let p = plan("plan1");
        let plans = Arc::new(TestPlans {
            stored: Mutex::new(HashMap::from([(p.id.clone(), p.clone())])),
            weights: Mutex::new(BTreeMap::from([("SPY".to_string(), 0.05)])),
            symbols: Mutex::new(vec!["SPY".into()]),
            last_extra: Mutex::new(vec![]),
        });
        let cal = Arc::new(TestCalendar {
            closed: AtomicBool::new(false),
        });
        let ctx = ExecCtx {
            user_id: user,
            account_id: account,
            broker: broker.clone(),
            store: Arc::new(store.clone()),
            plans: plans.clone(),
            calendar: cal.clone(),
            clock: clock.clone(),
            params: ExecParams {
                poll_seconds: 0.0,
                order_timeout_seconds: 0.2,
                ..Default::default()
            },
            live_enabled: false,
        };
        H {
            ctx,
            broker,
            store,
            clock,
            plans,
            cal,
            plan: p,
        }
    }

    impl H {
        async fn run(&self, submit: bool) -> ExecResult {
            run_cycle(&self.ctx, &self.plan, submit).await.unwrap()
        }
        fn posts(&self) -> Vec<OrderRequest> {
            self.broker.s.lock().posts.clone()
        }
        fn holdings(&self) -> BTreeMap<String, Decimal> {
            self.broker
                .s
                .lock()
                .holdings
                .iter()
                .filter(|(_, q)| !q.is_zero())
                .map(|(k, v)| (k.clone(), *v))
                .collect()
        }
        fn set_now(&self, s: &str) {
            *self.clock.0.lock() = ts(s);
        }
        fn behave(&self, f: impl Fn(&OrderRequest, usize) -> Behavior + Send + Sync + 'static) {
            *self.broker.behavior.lock() = Box::new(f);
        }
        async fn intents(&self) -> Vec<store::Intent> {
            self.store
                .intents(self.ctx.user_id, self.ctx.account_id, None, false)
                .await
                .unwrap()
        }
        async fn session(&self, date: &str) -> Option<store::SessionRow> {
            self.store
                .get_session(self.ctx.user_id, self.ctx.account_id, day(date))
                .await
                .unwrap()
        }
        fn use_plan(&mut self, p: ExecPlan, weights: &[(&str, f64)]) {
            self.plans.stored.lock().insert(p.id.clone(), p.clone());
            *self.plans.weights.lock() = weights.iter().map(|(s, w)| (s.to_string(), *w)).collect();
            *self.plans.symbols.lock() = weights.iter().map(|(s, _)| s.to_string()).collect();
            self.plan = p;
        }
    }

    use kawanan_app::exec::store;

    fn pair_plan() -> ExecPlan {
        ExecPlan {
            pairs: vec![("SPY".into(), "TLT".into())],
            ..plan("pair")
        }
    }

    #[tokio::test]
    async fn preview_is_read_only() {
        let h = setup();
        let r = h.run(false).await;
        assert_eq!(r.status, "preview", "{:?}", r.reasons);
        assert_eq!(r.orders[0].qty, d("5"));
        assert_eq!(r.actual_positions, Some(BTreeMap::new()));
        assert!(h.posts().is_empty() && h.broker.s.lock().deletes.is_empty());
        assert!(h.session("2026-12-04").await.is_none());
        assert!(h.intents().await.is_empty());
        assert!(
            h.store
                .list_batches(h.ctx.user_id, h.ctx.account_id)
                .await
                .unwrap()
                .is_empty()
        );
    }

    #[tokio::test]
    async fn partial_research_run_cannot_execute() {
        let h = setup();
        h.plans.stored.lock().insert(
            "plan1".into(),
            ExecPlan {
                research_ok: false,
                ..plan("plan1")
            },
        );
        let r = h.run(true).await;
        assert_eq!(r.status, "error");
        assert!(h.posts().is_empty());
    }

    #[tokio::test]
    async fn submit_persists_before_post_and_repeat_is_idempotent() {
        let h = setup();
        *h.broker.probe.lock() = Some((h.store.clone(), h.ctx.user_id, h.ctx.account_id));
        let first = h.run(true).await;
        let second = h.run(true).await;
        assert_eq!(first.status, "complete", "{:?}", first.reasons);
        assert!(
            second.status == "complete" && second.orders.is_empty(),
            "{:?}",
            second.reasons
        );
        assert_eq!(h.holdings(), BTreeMap::from([("SPY".to_string(), d("5"))]));
        assert_eq!(h.posts().len(), 1);
        assert_eq!(
            h.broker.s.lock().states_at_submit,
            vec![IntentState::Submitting]
        );
        assert_eq!(
            h.store
                .fills(h.ctx.user_id, h.ctx.account_id)
                .await
                .unwrap()
                .len(),
            1
        );
        assert_eq!(first.realized_pnl, Some(Decimal::ZERO));
        let id = &first.orders[0].client_order_id;
        assert!(id.len() <= 36 && id.starts_with("kwn-"), "{id}");
    }

    #[tokio::test]
    async fn timeout_never_retries_and_restart_remains_unhedged() {
        let h = setup();
        h.behave(|_, _| Behavior::Lose);
        let first = h.run(true).await;
        let second = h.run(true).await;
        assert_eq!(
            (first.status.as_str(), second.status.as_str()),
            ("unhedged", "unhedged"),
            "{:?}",
            second.reasons
        );
        assert!(first.halted && second.halted);
        assert_eq!(h.posts().len(), 1);
        assert_eq!(h.intents().await[0].state, IntentState::Unknown);
        assert!(!serde_json::to_string(&first).unwrap().contains("sensitive"));
    }

    #[tokio::test]
    async fn unsafe_broker_snapshot_fails_closed() {
        for change in [
            "external_position",
            "external_order",
            "blocked",
            "missing_baseline",
            "stale_quote",
            "crossed_quote",
            "fractional_position",
        ] {
            let h = setup();
            {
                let mut s = h.broker.s.lock();
                match change {
                    "external_position" => {
                        s.holdings.insert("OTHER".into(), d("1"));
                    }
                    "fractional_position" => {
                        s.holdings.insert("SPY".into(), d("0.5"));
                    }
                    "external_order" => s.external_orders.push(BrokerOrder {
                        id: "x".into(),
                        client_order_id: Some("not-ours".into()),
                        symbol: "SPY".into(),
                        side: Side::Buy,
                        qty: d("1"),
                        filled_qty: Decimal::ZERO,
                        filled_avg_price: None,
                        status: OrderStatus::New,
                    }),
                    "blocked" => s.can_trade = false,
                    "missing_baseline" => s.baseline = None,
                    "stale_quote" => s.quote_age = 120,
                    _ => {
                        s.bid = d("101");
                        s.ask = d("100");
                    }
                }
            }
            let r = h.run(true).await;
            assert_eq!(r.status, "error", "{change}");
            assert!(
                h.posts().is_empty() && h.broker.s.lock().deletes.is_empty(),
                "{change}"
            );
        }
    }

    #[tokio::test]
    async fn corrupt_or_ineligible_artifact_never_orders() {
        let mut h = setup();
        h.plan.eligible = false; // differs from the stored artifact and is not a cash plan
        assert_eq!(h.run(true).await.status, "error");
        h.plans.stored.lock().insert("plan1".into(), h.plan.clone());
        assert_eq!(h.run(true).await.status, "error");
        assert!(h.posts().is_empty());
    }

    #[tokio::test]
    async fn exact_loss_limit_latches_after_recovery() {
        let h = setup();
        h.broker.s.lock().equity = d("9500");
        let r = h.run(true).await;
        assert!(r.halted && h.posts().is_empty(), "{:?}", r.reasons);
        h.broker.s.lock().equity = d("10000");
        let again = h.run(true).await;
        assert!(again.halted && h.posts().is_empty());
        assert!(h.session("2026-12-04").await.unwrap().halted);
    }

    #[tokio::test]
    async fn missed_window_and_closed_market_do_not_open() {
        let h = setup();
        h.set_now("2026-12-04T00:30:00Z");
        let late = h.run(false).await;
        assert!(
            late.status == "missed_window" && late.orders.is_empty(),
            "{:?}",
            late.reasons
        );
        h.cal.closed.store(true, Ordering::SeqCst);
        assert_eq!(h.run(true).await.status, "market_closed");
        assert!(h.posts().is_empty());
    }

    #[tokio::test]
    async fn pair_reductions_skip_rounding_guard_and_flat_late_pair_misses_window() {
        let mut h = setup();
        h.use_plan(pair_plan(), &[("SPY", 0.05), ("TLT", 0.05)]);
        let r = h.run(true).await;
        assert_eq!(r.status, "complete", "{:?}", r.reasons);
        assert_eq!(h.holdings().len(), 2);

        h.set_now("2026-12-07T00:03:00Z");
        h.use_plan(pair_plan(), &[("SPY", 0.005), ("TLT", 0.005)]);
        let reduced = h.run(true).await;
        assert_eq!(reduced.status, "complete", "{:?}", reduced.reasons);
        let tail: Vec<_> = h.posts()[2..]
            .iter()
            .map(|p| (p.symbol.clone(), p.side))
            .collect();
        assert_eq!(
            tail,
            vec![
                ("SPY".to_string(), Side::Sell),
                ("TLT".to_string(), Side::Sell)
            ]
        );
        assert!(h.holdings().is_empty());

        h.set_now("2026-12-08T00:30:00Z");
        h.use_plan(pair_plan(), &[("SPY", 0.05), ("TLT", 0.05)]);
        let late = h.run(true).await;
        assert!(
            late.status == "missed_window" && late.orders.is_empty(),
            "{:?}",
            late.reasons
        );
        assert_eq!(h.posts().len(), 4);
    }

    #[tokio::test]
    async fn nonblocking_lock_prevents_second_runner() {
        let h = setup();
        let _held = h
            .store
            .try_lock(h.ctx.user_id, h.ctx.account_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(h.run(true).await.status, "runner_busy");
        assert!(h.posts().is_empty());
    }

    #[tokio::test]
    async fn rejected_order_flattens_only_managed_book_and_halts() {
        let h = setup();
        h.behave(|_, _| Behavior::Reject);
        let r = h.run(true).await;
        assert!(
            r.status == "failed" && r.halted,
            "{} {:?}",
            r.status,
            r.reasons
        );
        assert!(h.holdings().is_empty());
        assert_eq!(h.posts().len(), 1);
    }

    #[tokio::test]
    async fn uncertain_transport_found_by_client_id_is_not_resent() {
        let h = setup();
        h.behave(|_, _| Behavior::LoseAfterFill);
        let r = h.run(true).await;
        assert_eq!(r.status, "complete", "{:?}", r.reasons);
        assert_eq!(h.holdings().get("SPY"), Some(&d("5")));
        assert_eq!(h.posts().len(), 1);
    }

    #[tokio::test]
    async fn partial_fill_timeout_cancels_then_closes_actual_quantity() {
        let mut h = setup();
        h.ctx.params.order_timeout_seconds = 0.0;
        h.behave(|_, n| {
            if n == 0 {
                Behavior::Partial(d("2"))
            } else {
                Behavior::Fill
            }
        });
        let r = h.run(true).await;
        assert!(
            r.status == "failed" && r.halted,
            "{} {:?}",
            r.status,
            r.reasons
        );
        assert!(h.holdings().is_empty());
        let posts = h.posts();
        assert_eq!(
            posts.iter().map(|p| p.qty).collect::<Vec<_>>(),
            vec![d("5"), d("2")]
        );
        assert_eq!(posts[1].side, Side::Sell);
        assert_eq!(h.broker.s.lock().deletes, vec!["order-1".to_string()]);
        assert_eq!(r.fills.len(), 2);
    }

    #[tokio::test]
    async fn short_target_is_rejected_for_the_whole_basket() {
        let mut h = setup();
        h.use_plan(pair_plan(), &[("SPY", 0.05), ("TLT", -0.05)]);
        let r = h.run(true).await;
        assert_eq!(r.status, "error");
        assert_eq!(
            r.reasons,
            vec!["short targets are not supported on paper".to_string()]
        );
        assert!(h.posts().is_empty());
    }

    #[tokio::test]
    async fn failed_second_leg_compensates_first_and_persists_halt() {
        let mut h = setup();
        h.use_plan(pair_plan(), &[("SPY", 0.05), ("TLT", 0.05)]);
        h.behave(|req, _| {
            if req.symbol == "TLT" {
                Behavior::Reject
            } else {
                Behavior::Fill
            }
        });
        let r = h.run(true).await;
        assert!(
            r.status == "failed" && r.halted,
            "{} {:?}",
            r.status,
            r.reasons
        );
        let seen: Vec<_> = h
            .posts()
            .iter()
            .map(|p| (p.symbol.clone(), p.side, p.qty))
            .collect();
        assert_eq!(
            seen,
            vec![
                ("SPY".into(), Side::Buy, d("5")),
                ("TLT".into(), Side::Buy, d("5")),
                ("SPY".into(), Side::Sell, d("5"))
            ]
        );
        assert!(h.holdings().is_empty());
        assert!(h.session("2026-12-04").await.unwrap().halted);
    }

    #[tokio::test]
    async fn definitive_rejection_compensates_filled_leg() {
        let mut h = setup();
        h.use_plan(pair_plan(), &[("SPY", 0.05), ("TLT", 0.05)]);
        h.behave(|req, _| {
            if req.symbol == "TLT" {
                Behavior::RejectHard("HTTP 422")
            } else {
                Behavior::Fill
            }
        });
        let r = h.run(true).await;
        assert!(r.status == "failed" && r.halted, "{:?}", r.reasons);
        let rejected = h
            .intents()
            .await
            .into_iter()
            .find(|i| i.symbol == "TLT")
            .unwrap();
        assert_eq!(rejected.state, IntentState::Rejected);
        assert_eq!(
            rejected.error.as_deref(),
            Some("broker rejected order (HTTP 422)")
        );
        assert!(h.holdings().is_empty());
        assert!(h.session("2026-12-04").await.unwrap().halted);
    }

    #[tokio::test]
    async fn uncertain_compensation_remains_unhedged_without_reposting() {
        let mut h = setup();
        h.use_plan(pair_plan(), &[("SPY", 0.05), ("TLT", 0.05)]);
        h.behave(|req, _| match (req.symbol.as_str(), req.side) {
            ("TLT", _) => Behavior::RejectHard("HTTP 422"),
            ("SPY", Side::Sell) => Behavior::Lose,
            _ => Behavior::Fill,
        });
        let first = h.run(true).await;
        assert!(
            first.status == "unhedged" && first.halted,
            "{} {:?}",
            first.status,
            first.reasons
        );
        assert_eq!(h.holdings(), BTreeMap::from([("SPY".to_string(), d("5"))]));
        assert!(
            first
                .unresolved_risk
                .iter()
                .any(|v| v["symbol"] == "SPY" && v["qty"] == "5")
        );
        assert!(h.session("2026-12-04").await.unwrap().halted);
        let posted = h.posts().len();
        let again = h.run(true).await;
        assert_eq!(again.status, "unhedged", "{:?}", again.reasons);
        assert_eq!(h.posts().len(), posted);
        assert_eq!(h.holdings(), BTreeMap::from([("SPY".to_string(), d("5"))]));
    }

    #[tokio::test]
    async fn crashed_prepared_batch_is_canceled_without_post() {
        let h = setup();
        let batch = Batch {
            id: "crashedbatch0001".into(),
            account_id: h.ctx.account_id,
            portfolio_id: "plan1".into(),
            signal_session: day("2026-12-03"),
            state: BatchState::Prepared,
            pre_positions: BTreeMap::new(),
            error: None,
        };
        let intent = NewIntent {
            client_order_id: "kwn-crashed-0-aaaaaaaa".into(),
            symbol: "SPY".into(),
            side: Side::Buy,
            qty: d("5"),
        };
        assert!(
            h.store
                .claim_batch(h.ctx.user_id, &batch, &[intent])
                .await
                .unwrap()
        );
        let r = h.run(true).await;
        assert!(
            r.status == "failed" && r.halted,
            "{} {:?}",
            r.status,
            r.reasons
        );
        assert!(h.posts().is_empty());
        assert_eq!(h.intents().await[0].state, IntentState::Canceled);
    }

    #[tokio::test]
    async fn preview_after_submit_reconciles_without_writing() {
        let h = setup();
        h.run(true).await;
        let (intents, fills) = (
            h.intents().await,
            h.store
                .fills(h.ctx.user_id, h.ctx.account_id)
                .await
                .unwrap(),
        );
        let r = h.run(false).await;
        assert_eq!(r.status, "preview", "{:?}", r.reasons);
        assert_eq!(
            r.actual_positions,
            Some(BTreeMap::from([("SPY".to_string(), d("5"))]))
        );
        assert_eq!(
            r.actual_exposures,
            Some(BTreeMap::from([("SPY".to_string(), 0.05)]))
        );
        assert_eq!(h.posts().len(), 1);
        assert_eq!(h.intents().await, intents);
        assert_eq!(
            h.store
                .fills(h.ctx.user_id, h.ctx.account_id)
                .await
                .unwrap(),
            fills
        );
    }

    #[tokio::test]
    async fn reduce_then_reopen_next_session_records_fifo_pnl() {
        let mut h = setup();
        assert_eq!(h.run(true).await.status, "complete");
        h.set_now("2026-12-05T00:03:00Z");
        h.use_plan(plan("plan1"), &[("SPY", 0.0)]);
        assert_eq!(h.run(true).await.status, "complete");
        assert!(h.holdings().is_empty());
        h.set_now("2026-12-06T00:03:00Z");
        h.use_plan(plan("plan1"), &[("SPY", 0.05)]);
        let r = h.run(true).await;
        assert_eq!(r.status, "complete", "{:?}", r.reasons);
        assert_eq!(h.holdings().get("SPY"), Some(&d("5")));
        assert_eq!(r.realized_pnl, Some(Decimal::ZERO));
        assert_eq!(
            h.posts().iter().map(|p| p.side).collect::<Vec<_>>(),
            vec![Side::Buy, Side::Sell, Side::Buy]
        );
    }

    #[tokio::test]
    async fn duplicate_fill_activities_do_not_double_account() {
        let h = setup();
        h.run(true).await;
        let dup = h.broker.s.lock().fills[0].clone();
        h.broker.s.lock().fills.push(dup);
        let r = h.run(false).await;
        assert_eq!(r.status, "preview", "{:?}", r.reasons);
        assert_eq!(
            r.actual_positions,
            Some(BTreeMap::from([("SPY".to_string(), d("5"))]))
        );
        assert_eq!(r.realized_pnl, Some(Decimal::ZERO));
        assert_eq!(
            h.store
                .fills(h.ctx.user_id, h.ctx.account_id)
                .await
                .unwrap()
                .len(),
            1
        );
    }

    #[tokio::test]
    async fn external_fill_and_identity_mismatch_fail_closed() {
        let h = setup();
        h.run(true).await;
        let mut stranger = h.broker.s.lock().fills[0].clone();
        stranger.activity_id = "fill-x".into();
        stranger.order_id = "order-x".into();
        stranger.client_order_id = Some("foreign".into());
        h.broker.s.lock().fills.push(stranger);
        assert_eq!(h.run(false).await.status, "error");
        h.broker.s.lock().fills.pop();
        h.broker.s.lock().orders[0].symbol = "OTHER".into();
        assert_eq!(
            h.run(false).await.reasons,
            vec!["broker order identity mismatch".to_string()]
        );
    }

    #[tokio::test]
    async fn cash_budget_is_not_replaced_by_leverage() {
        let h = setup();
        h.broker.s.lock().cash = d("100");
        let r = h.run(true).await;
        assert_eq!(r.status, "error");
        assert!(h.posts().is_empty());
    }

    #[tokio::test]
    async fn price_gap_cap_breach_flattens_managed_book() {
        let h = setup();
        h.broker.s.lock().gap = Some((d("299"), d("300")));
        let r = h.run(true).await;
        assert!(
            r.status == "failed" && r.halted,
            "{} {:?}",
            r.status,
            r.reasons
        );
        assert_eq!(
            h.posts().iter().map(|p| p.side).collect::<Vec<_>>(),
            vec![Side::Buy, Side::Sell]
        );
        assert_eq!(r.actual_positions, Some(BTreeMap::new()));
        assert_eq!(r.actual_exposures, Some(BTreeMap::new()));
    }

    #[tokio::test]
    async fn same_session_cap_correction_reduces_and_is_idempotent() {
        let mut h = setup();
        h.ctx.params.max_gross_exposure = 0.5;
        assert_eq!(h.run(true).await.status, "complete");
        assert_eq!(h.holdings().get("SPY"), Some(&d("5")));
        {
            let mut s = h.broker.s.lock();
            s.bid = d("299");
            s.ask = d("300");
        }
        let corrected = h.run(true).await;
        assert_eq!(corrected.status, "complete", "{:?}", corrected.reasons);
        assert_eq!(h.holdings().get("SPY"), Some(&d("3")));
        assert_eq!(corrected.actual_exposures.as_ref().unwrap()["SPY"], 0.09);
        h.ctx.params.max_gross_exposure = 0.05;
        let gross = h.run(true).await;
        assert_eq!(gross.status, "complete", "{:?}", gross.reasons);
        assert_eq!(h.holdings().get("SPY"), Some(&d("1")));
        assert_eq!(gross.actual_exposures.as_ref().unwrap()["SPY"], 0.03);
        let repeated = h.run(true).await;
        assert!(repeated.status == "complete" && repeated.orders.is_empty());
        let ids: Vec<_> = h
            .posts()
            .iter()
            .map(|p| p.client_order_id.clone())
            .collect();
        assert_eq!(ids.len(), 3);
        assert_eq!(
            ids.iter().collect::<std::collections::BTreeSet<_>>().len(),
            3
        );
    }

    #[tokio::test]
    async fn successful_cash_plan_can_reduce_managed_holdings() {
        let mut h = setup();
        assert_eq!(h.run(true).await.status, "complete");
        h.set_now("2026-12-07T00:03:00Z");
        h.use_plan(
            ExecPlan {
                eligible: false,
                is_cash: true,
                ..plan("cash")
            },
            &[],
        );
        let r = h.run(true).await;
        assert_eq!(r.status, "complete", "{:?}", r.reasons);
        assert_eq!(*h.plans.last_extra.lock(), vec!["SPY".to_string()]);
        assert_eq!(r.actual_positions, Some(BTreeMap::new()));
        assert_eq!(
            h.posts().iter().map(|p| p.side).collect::<Vec<_>>(),
            vec![Side::Buy, Side::Sell]
        );
    }

    fn idx_rules() -> InstrumentRules {
        InstrumentRules {
            qty_step: d("100"),
            price_tick: PriceTick::Idx,
            min_notional: Decimal::ZERO,
            tradable: true,
            limit_orders: true,
        }
    }

    fn idx_harness(bid: &str, ask: &str) -> H {
        let mut h = setup();
        {
            let mut s = h.broker.s.lock();
            s.equity = d("10000000");
            s.cash = d("10000000");
            s.baseline = Some(d("10000000"));
            s.bid = d(bid);
            s.ask = d(ask);
            s.rules = idx_rules();
        }
        h.use_plan(plan("idx"), &[("BBCA.JK", 0.1)]);
        h
    }

    #[tokio::test]
    async fn idx_lot_rounding_floors_150_shares_to_100() {
        let h = idx_harness("6475", "6500"); // 1,000,000 / 6,500 = 153 shares
        let r = h.run(true).await;
        assert_eq!(r.status, "complete", "{:?}", r.reasons);
        assert_eq!(h.posts()[0].qty, d("100"));
        assert_eq!(h.posts()[0].order_type, OrderType::Limit);
    }

    #[tokio::test]
    async fn idx_limit_prices_round_to_tick_toward_the_book() {
        let h = idx_harness("4985", "4987");
        let r = h.run(true).await;
        assert_eq!(r.status, "complete", "{:?}", r.reasons);
        assert_eq!(h.posts()[0].qty, d("200"));
        assert_eq!(h.posts()[0].limit_price, Some(d("4990"))); // buy 4,987 -> 4,990
        h.set_now("2026-12-05T00:03:00Z");
        *h.plans.weights.lock() = BTreeMap::from([("BBCA.JK".to_string(), 0.0)]);
        assert_eq!(h.run(true).await.status, "complete");
        assert_eq!(h.posts()[1].limit_price, Some(d("4980"))); // sell 4,985 -> 4,980
    }

    #[tokio::test]
    async fn live_account_requires_enable_live_to_submit_but_previews() {
        let mut h = setup();
        h.broker.s.lock().env = Env::Live;
        assert_eq!(h.run(false).await.status, "preview");
        let err = run_cycle(&h.ctx, &h.plan, true).await.err().unwrap();
        assert_eq!(
            err.to_string(),
            "live trading is not enabled for this account"
        );
        assert!(h.posts().is_empty());
        h.ctx.live_enabled = true;
        assert_eq!(h.run(true).await.status, "complete");
    }
    #[tokio::test]
    async fn paper_broker_submits_in_window_and_is_idempotent() {
        use kawanan_app::exec::paper::{MemPaperLedger, PaperBroker, StaticMarket};
        let (acct, user) = (Uuid::new_v4(), Uuid::new_v4());
        let now = ts("2026-12-28T00:01:00Z");
        let clock = Arc::new(TestClock(Mutex::new(now)));
        let market = Arc::new(StaticMarket {
            quotes: Mutex::new(HashMap::from([(
                "BTCUSDT".to_string(),
                Quote {
                    bid: d("99"),
                    ask: d("101"),
                    last: d("100"),
                    ts: now,
                },
            )])),
            rules: InstrumentRules {
                qty_step: d("0.0001"),
                price_tick: PriceTick::None,
                min_notional: d("1"),
                tradable: true,
                limit_orders: false,
            },
        });
        let ledger = Arc::new(MemPaperLedger::with_cash(acct, "USDT", d("10000")));
        let broker = Arc::new(PaperBroker::new(
            acct,
            Venue::Paper,
            Env::Paper,
            "USDT",
            10.0,
            5.0,
            ledger,
            market,
        ));
        let p = plan("p1");
        let plans = Arc::new(TestPlans {
            stored: Mutex::new(HashMap::from([(p.id.clone(), p.clone())])),
            weights: Mutex::new(BTreeMap::from([("BTCUSDT".to_string(), 0.05)])),
            symbols: Mutex::new(vec!["BTCUSDT".into()]),
            last_extra: Mutex::new(vec![]),
        });
        let ctx = ExecCtx {
            user_id: user,
            account_id: acct,
            broker: broker.clone(),
            store: Arc::new(MemExecStore::new()),
            plans,
            calendar: Arc::new(CryptoCalendar),
            clock,
            params: ExecParams {
                poll_seconds: 0.01,
                order_timeout_seconds: 2.0,
                ..Default::default()
            },
            live_enabled: false,
        };
        let first = run_cycle(&ctx, &p, true).await.unwrap();
        assert_eq!(first.status, "complete", "{:?}", first.reasons);
        assert_eq!(first.orders.len(), 1);
        assert_eq!(first.orders[0].symbol, "BTCUSDT");
        assert_eq!(first.orders[0].side, Side::Buy);
        assert!(first.orders[0].qty > Decimal::ZERO);
        assert_eq!(first.fills.len(), 1);
        let pos = broker.positions().await.unwrap();
        assert_eq!(pos.len(), 1);
        assert_eq!(pos[0].symbol, "BTCUSDT");
        assert!(broker.account().await.unwrap().cash < d("10000"));

        let second = run_cycle(&ctx, &p, true).await.unwrap();
        assert!(
            second.status == "complete" && second.orders.is_empty(),
            "{:?}",
            second.reasons
        );
        assert_eq!(broker.positions().await.unwrap(), pos);
    }
}
