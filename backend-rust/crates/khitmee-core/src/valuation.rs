//! Exact ERPNext FIFO and Moving Average stock valuation engine.
//!
//! Faithfully mirrors `erpnext/stock/valuation.py::FIFOValuation` and
//! `erpnext/stock/stock_ledger.py::update_entries_after::{process_sle, update_queue_values, get_moving_average_values}`
//! using Python float operand order and ERPNext `flt()` rounding.

use crate::rounding::{
    clean_zero, decimal_from_python_f64, decimal_to_clean_f64, flt_f64, flt_python_decimal,
    format_python_float, round_off_if_near_zero_f64,
};
use khitmee_proto::{FallbackReason, RoundingMethod, ValuationMethod};
use rust_decimal::Decimal;
use std::str::FromStr;

/// Single FIFO layer `[qty, rate]` in `tabStock Ledger Entry.stock_queue`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FifoLayer {
    pub qty: Decimal,
    pub rate: Decimal,
}

impl FifoLayer {
    pub fn new(qty: Decimal, rate: Decimal) -> Self {
        Self {
            qty: clean_zero(qty),
            rate: clean_zero(rate),
        }
    }
}

/// Parse ERPNext's `stock_queue` JSON string (`"[[qty, rate], ...]"`).
/// Returns `FallbackReason::UnknownEdgeCase` if malformed so we fail closed.
pub fn parse_stock_queue(raw: Option<&str>) -> Result<Vec<FifoLayer>, FallbackReason> {
    let text = match raw {
        Some(s) if !s.trim().is_empty() => s.trim(),
        _ => return Ok(Vec::new()),
    };
    let value: serde_json::Value = serde_json::from_str(text)
        .map_err(|_| FallbackReason::UnknownEdgeCase("malformed_stock_queue".to_string()))?;
    let arr = value
        .as_array()
        .ok_or_else(|| FallbackReason::UnknownEdgeCase("stock_queue_not_array".to_string()))?;

    let mut layers = Vec::with_capacity(arr.len());
    for entry in arr {
        let pair = entry
            .as_array()
            .filter(|a| a.len() == 2)
            .ok_or_else(|| FallbackReason::UnknownEdgeCase("stock_queue_bad_pair".to_string()))?;
        let qty = json_num_to_decimal(&pair[0])?;
        let rate = json_num_to_decimal(&pair[1])?;
        layers.push(FifoLayer::new(qty, rate));
    }
    Ok(layers)
}

fn json_num_to_decimal(v: &serde_json::Value) -> Result<Decimal, FallbackReason> {
    match v {
        serde_json::Value::Number(n) => {
            if let Ok(d) = Decimal::from_str(&n.to_string()) {
                Ok(clean_zero(d))
            } else if let Some(f) = n.as_f64() {
                Decimal::from_f64_retain(f)
                    .map(clean_zero)
                    .ok_or_else(|| FallbackReason::UnknownEdgeCase("non_finite_queue_num".to_string()))
            } else {
                Err(FallbackReason::UnknownEdgeCase("invalid_queue_num".to_string()))
            }
        }
        _ => Err(FallbackReason::UnknownEdgeCase("queue_elem_not_number".to_string())),
    }
}

/// Serialize `stock_queue` identically to Python `json.dumps(queue)` (`[[qty, rate], ...]`).
pub fn serialize_stock_queue(layers: &[FifoLayer], empty_sentinel_zero_int: bool) -> String {
    if layers.is_empty() {
        return "[]".to_string();
    }
    let mut out = String::with_capacity(layers.len() * 24 + 2);
    out.push('[');
    for (idx, layer) in layers.iter().enumerate() {
        if idx > 0 {
            out.push_str(", ");
        }
        out.push('[');
        if empty_sentinel_zero_int && layers.len() == 1 && layer.qty.is_zero() {
            out.push('0');
        } else {
            out.push_str(&format_python_float(decimal_to_clean_f64(layer.qty)));
        }
        out.push_str(", ");
        out.push_str(&format_python_float(decimal_to_clean_f64(layer.rate)));
        out.push(']');
    }
    out.push(']');
    out
}

/// Running valuation state for a single `(item_code, warehouse)` coordinate inside one transaction.
///
/// Multiple rows in the same voucher touching the same `(item_code, warehouse)` sequentially
/// mutate this struct in `idx` order so every subsequent SLE sees the exact prior row's state.
#[derive(Debug, Clone)]
pub struct WarehouseValuationState {
    pub qty_after_transaction: Decimal,
    pub valuation_rate: Decimal,
    pub stock_value: Decimal,
    pub prev_stock_value: Decimal,
    pub stock_queue: Vec<FifoLayer>,
}

impl WarehouseValuationState {
    pub fn empty() -> Self {
        Self {
            qty_after_transaction: Decimal::ZERO,
            valuation_rate: Decimal::ZERO,
            stock_value: Decimal::ZERO,
            prev_stock_value: Decimal::ZERO,
            stock_queue: Vec::new(),
        }
    }

    pub fn from_prev_sle(
        qty_after_transaction: Decimal,
        valuation_rate: Decimal,
        stock_value: Decimal,
        stock_queue_json: Option<&str>,
    ) -> Result<Self, FallbackReason> {
        let stock_queue = parse_stock_queue(stock_queue_json)?;
        Ok(Self {
            qty_after_transaction: clean_zero(qty_after_transaction),
            valuation_rate: clean_zero(valuation_rate),
            stock_value: clean_zero(stock_value),
            prev_stock_value: clean_zero(stock_value),
            stock_queue,
        })
    }
}

/// Rounding/precision context needed for SLE valuation calculations.
#[derive(Debug, Clone, Copy)]
pub struct ValuationContext {
    pub valuation_method: ValuationMethod,
    pub currency_precision: i32,
    pub float_precision: i32,
    pub rounding_method: RoundingMethod,
}

/// Computed SLE valuation outputs matching every column of `tabStock Ledger Entry`
/// plus the exact `outgoing_unit_rate` needed for `Sales Invoice Item.incoming_rate` /
/// `Stock Entry Detail.basic_rate`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SleValuationOutput {
    pub actual_qty: Decimal,
    pub qty_after_transaction: Decimal,
    pub incoming_rate: Decimal,
    pub outgoing_rate: Decimal,
    pub valuation_rate: Decimal,
    pub stock_value: Decimal,
    pub stock_value_difference: Decimal,
    pub stock_queue_json: String,
    /// Exact unit cost of consumed stock (`consumed_value / abs(actual_qty)` for FIFO,
    /// `prev_valuation_rate` for Moving Average), matching `SII.incoming_rate` / `SED.basic_rate`.
    pub consumed_unit_rate: Decimal,
}

/// Compute `stock_qty = qty * conversion_factor`, applying ERPNext precision rules.
pub fn compute_stock_qty(
    qty: Decimal,
    conversion_factor: Decimal,
    float_precision: i32,
    rounding_method: RoundingMethod,
) -> Decimal {
    let product = decimal_to_clean_f64(qty) * decimal_to_clean_f64(conversion_factor);
    decimal_from_python_f64(flt_f64(product, Some(float_precision), rounding_method))
}

#[inline]
fn flt_py(value: Decimal, precision: Option<i32>, method: RoundingMethod) -> Decimal {
    flt_python_decimal(value, precision, method)
}

#[inline]
fn py_add(a: Decimal, b: Decimal) -> Decimal {
    decimal_from_python_f64(decimal_to_clean_f64(a) + decimal_to_clean_f64(b))
}

#[inline]
fn py_mul(a: Decimal, b: Decimal) -> Decimal {
    decimal_from_python_f64(decimal_to_clean_f64(a) * decimal_to_clean_f64(b))
}

#[inline]
fn py_div(a: Decimal, b: Decimal) -> Decimal {
    decimal_from_python_f64(decimal_to_clean_f64(a) / decimal_to_clean_f64(b))
}

#[inline]
fn round_off_py(value: f64) -> Decimal {
    decimal_from_python_f64(round_off_if_near_zero_f64(value, 7))
}

/// Process an outgoing stock movement (`stock_qty > 0`, recorded as `actual_qty = -stock_qty`).
///
/// Strictly enforces Set A no-negative-stock invariant: if available stock is insufficient
/// or queue has negative layers, returns `Err(FallbackReason::NegativeStockOrZeroBalance)`.
pub fn process_outgoing(
    state: &mut WarehouseValuationState,
    outgoing_qty: Decimal,
    ctx: ValuationContext,
) -> Result<SleValuationOutput, FallbackReason> {
    if outgoing_qty <= Decimal::ZERO {
        return Err(FallbackReason::UnknownEdgeCase(
            "non_positive_outgoing_qty".to_string(),
        ));
    }

    let actual_qty = -outgoing_qty;
    let new_qty_raw = round_off_py(
        decimal_to_clean_f64(state.qty_after_transaction) + decimal_to_clean_f64(actual_qty),
    );
    let new_qty_rounded = flt_py(new_qty_raw, Some(ctx.float_precision), ctx.rounding_method);
    if new_qty_raw < Decimal::ZERO || new_qty_rounded < Decimal::ZERO {
        return Err(FallbackReason::NegativeStockOrZeroBalance);
    }

    let consumed_unit_rate = match ctx.valuation_method {
        ValuationMethod::Fifo => apply_fifo_outgoing(state, outgoing_qty, new_qty_raw, ctx)?,
        ValuationMethod::MovingAverage => apply_ma_outgoing(state, actual_qty, new_qty_raw, ctx)?,
    };

    finalize_sle_state(state, actual_qty, Decimal::ZERO, consumed_unit_rate, ctx)
}

/// Process an incoming stock movement (`incoming_qty > 0`, `incoming_rate >= 0`).
pub fn process_incoming(
    state: &mut WarehouseValuationState,
    incoming_qty: Decimal,
    incoming_rate: Decimal,
    ctx: ValuationContext,
) -> Result<SleValuationOutput, FallbackReason> {
    if incoming_qty <= Decimal::ZERO {
        return Err(FallbackReason::UnknownEdgeCase(
            "non_positive_incoming_qty".to_string(),
        ));
    }
    if state.qty_after_transaction < Decimal::ZERO {
        return Err(FallbackReason::NegativeStockOrZeroBalance);
    }

    let actual_qty = incoming_qty;
    let new_qty_raw = round_off_py(
        decimal_to_clean_f64(state.qty_after_transaction) + decimal_to_clean_f64(actual_qty),
    );

    match ctx.valuation_method {
        ValuationMethod::Fifo => {
            apply_fifo_incoming(state, incoming_qty, incoming_rate, new_qty_raw, ctx)?;
        }
        ValuationMethod::MovingAverage => {
            apply_ma_incoming(state, incoming_qty, incoming_rate, new_qty_raw, ctx);
        }
    }

    finalize_sle_state(state, actual_qty, incoming_rate, incoming_rate, ctx)
}

fn queue_total_stock_and_value(queue: &[FifoLayer]) -> (f64, f64) {
    let mut total_qty = 0.0_f64;
    let mut total_value = 0.0_f64;
    for layer in queue {
        let qty = decimal_to_clean_f64(layer.qty);
        total_qty += qty;
        total_value += qty * decimal_to_clean_f64(layer.rate);
    }
    (
        round_off_if_near_zero_f64(total_qty, 7),
        round_off_if_near_zero_f64(total_value, 7),
    )
}

fn apply_fifo_outgoing(
    state: &mut WarehouseValuationState,
    outgoing_qty: Decimal,
    new_qty_raw: Decimal,
    ctx: ValuationContext,
) -> Result<Decimal, FallbackReason> {
    // Reject negative-balance existing queues in Set A (delegate to ERPNext Oracle).
    if state
        .stock_queue
        .iter()
        .any(|l| decimal_to_clean_f64(l.qty) < 0.0)
    {
        return Err(FallbackReason::NegativeStockOrZeroBalance);
    }
    let (available_in_queue, _) = queue_total_stock_and_value(&state.stock_queue);
    if round_off_if_near_zero_f64(
        available_in_queue - decimal_to_clean_f64(outgoing_qty),
        7,
    ) < 0.0
    {
        return Err(FallbackReason::NegativeStockOrZeroBalance);
    }

    let (_, prev_queue_val) = queue_total_stock_and_value(&state.stock_queue);

    // Pop FIFO layers from index 0 identically to `FIFOValuation.remove_stock`.
    let mut remaining = decimal_to_clean_f64(outgoing_qty);
    let mut consumed_value = 0.0_f64;
    while remaining > 0.0 {
        if state.stock_queue.is_empty() {
            return Err(FallbackReason::NegativeStockOrZeroBalance);
        }
        let head_qty = decimal_to_clean_f64(state.stock_queue[0].qty);
        let head_rate = decimal_to_clean_f64(state.stock_queue[0].rate);
        if remaining >= head_qty {
            consumed_value += head_qty * head_rate;
            remaining = round_off_if_near_zero_f64(remaining - head_qty, 7);
            state.stock_queue.remove(0);
        } else {
            consumed_value += remaining * head_rate;
            state.stock_queue[0].qty = decimal_from_python_f64(round_off_if_near_zero_f64(
                head_qty - remaining,
                7,
            ));
            remaining = 0.0;
        }
    }

    let (_, new_queue_val) = queue_total_stock_and_value(&state.stock_queue);
    let queue_delta = new_queue_val - prev_queue_val;

    state.qty_after_transaction = new_qty_raw;
    state.stock_value = round_off_py(decimal_to_clean_f64(state.stock_value) + queue_delta);

    if state.stock_queue.is_empty() {
        state
            .stock_queue
            .push(FifoLayer::new(Decimal::ZERO, state.valuation_rate));
    }

    if flt_f64(
        decimal_to_clean_f64(state.qty_after_transaction),
        Some(ctx.float_precision),
        ctx.rounding_method,
    ) != 0.0
    {
        state.valuation_rate = py_div(state.stock_value, state.qty_after_transaction);
    }

    let consumed_unit_rate = consumed_value / decimal_to_clean_f64(outgoing_qty);
    Ok(clean_zero(decimal_from_python_f64(consumed_unit_rate)))
}

fn apply_fifo_incoming(
    state: &mut WarehouseValuationState,
    incoming_qty: Decimal,
    incoming_rate: Decimal,
    new_qty_raw: Decimal,
    ctx: ValuationContext,
) -> Result<(), FallbackReason> {
    if state
        .stock_queue
        .iter()
        .any(|l| decimal_to_clean_f64(l.qty) < 0.0)
    {
        return Err(FallbackReason::NegativeStockOrZeroBalance);
    }

    let (_, prev_queue_val) = queue_total_stock_and_value(&state.stock_queue);

    // Identical to `FIFOValuation.add_stock`:
    if state.stock_queue.is_empty() {
        state
            .stock_queue
            .push(FifoLayer::new(Decimal::ZERO, Decimal::ZERO));
    }
    let incoming_qty_f = decimal_to_clean_f64(incoming_qty);
    let incoming_rate_f = decimal_to_clean_f64(incoming_rate);
    let last_index = state.stock_queue.len() - 1;
    let last_qty = decimal_to_clean_f64(state.stock_queue[last_index].qty);
    let last_rate = decimal_to_clean_f64(state.stock_queue[last_index].rate);
    if last_rate == incoming_rate_f {
        state.stock_queue[last_index].qty = decimal_from_python_f64(last_qty + incoming_qty_f);
    } else if last_qty > 0.0 {
        state
            .stock_queue
            .push(FifoLayer::new(incoming_qty, incoming_rate));
    } else {
        // Queue had `[0, old_rate]` placeholder -> replace with `[incoming_qty, incoming_rate]`.
        let combined = last_qty + incoming_qty_f;
        if combined > 0.0 {
            state.stock_queue[last_index] =
                FifoLayer::new(decimal_from_python_f64(combined), incoming_rate);
        } else {
            state.stock_queue[last_index].qty = decimal_from_python_f64(combined);
        }
    }

    let (_, new_queue_val) = queue_total_stock_and_value(&state.stock_queue);
    let queue_delta = new_queue_val - prev_queue_val;

    state.qty_after_transaction = new_qty_raw;
    state.stock_value = round_off_py(decimal_to_clean_f64(state.stock_value) + queue_delta);

    if flt_f64(
        decimal_to_clean_f64(state.qty_after_transaction),
        Some(ctx.float_precision),
        ctx.rounding_method,
    ) != 0.0
    {
        state.valuation_rate = py_div(state.stock_value, state.qty_after_transaction);
    }

    Ok(())
}

fn apply_ma_outgoing(
    state: &mut WarehouseValuationState,
    actual_qty: Decimal,
    new_qty_raw: Decimal,
    ctx: ValuationContext,
) -> Result<Decimal, FallbackReason> {
    if state.valuation_rate.is_zero() && !state.qty_after_transaction.is_zero() {
        return Err(FallbackReason::NegativeStockOrZeroBalance);
    }
    let outgoing_unit_rate = state.valuation_rate;
    state.qty_after_transaction = py_add(state.qty_after_transaction, actual_qty);
    state.stock_value = py_mul(state.qty_after_transaction, state.valuation_rate);

    let qty_rounded = flt_py(new_qty_raw, Some(ctx.float_precision), ctx.rounding_method);
    if !qty_rounded.is_zero() {
        state.valuation_rate = py_div(
            flt_py(state.stock_value, Some(ctx.currency_precision), ctx.rounding_method),
            qty_rounded,
        );
    }
    state.stock_queue.clear();
    Ok(clean_zero(outgoing_unit_rate))
}

fn apply_ma_incoming(
    state: &mut WarehouseValuationState,
    incoming_qty: Decimal,
    incoming_rate: Decimal,
    new_qty_raw: Decimal,
    ctx: ValuationContext,
) {
    if state.qty_after_transaction <= Decimal::ZERO {
        state.valuation_rate = incoming_rate;
    } else {
        let new_val = py_add(
            py_mul(state.qty_after_transaction, state.valuation_rate),
            py_mul(incoming_qty, incoming_rate),
        );
        state.valuation_rate = py_div(new_val, new_qty_raw);
    }
    state.qty_after_transaction = new_qty_raw;
    state.stock_value = py_mul(state.qty_after_transaction, state.valuation_rate);

    let qty_rounded = flt_py(new_qty_raw, Some(ctx.float_precision), ctx.rounding_method);
    if !qty_rounded.is_zero() {
        state.valuation_rate = py_div(
            flt_py(state.stock_value, Some(ctx.currency_precision), ctx.rounding_method),
            qty_rounded,
        );
    }
    state.stock_queue.clear();
}

/// Exact port of the tail of `update_entries_after.process_sle`:
/// - Rounds `stock_value` to `currency_precision` (zeroing it if rounded qty is 0).
/// - Computes `stock_value_difference = new_stock_value - prev_stock_value` (zero drift!).
/// - Updates `prev_stock_value` for subsequent rows in the same voucher.
/// - Rounds `qty_after_transaction` to `float_precision`.
fn finalize_sle_state(
    state: &mut WarehouseValuationState,
    actual_qty: Decimal,
    incoming_rate: Decimal,
    consumed_unit_rate: Decimal,
    ctx: ValuationContext,
) -> Result<SleValuationOutput, FallbackReason> {
    let qty_after = flt_py(
        state.qty_after_transaction,
        Some(ctx.float_precision),
        ctx.rounding_method,
    );
    let mut rounded_stock_value = flt_py(
        state.stock_value,
        Some(ctx.currency_precision),
        ctx.rounding_method,
    );
    if qty_after.is_zero() {
        rounded_stock_value = Decimal::ZERO;
    }

    let stock_value_difference = clean_zero(decimal_from_python_f64(
        decimal_to_clean_f64(rounded_stock_value) - decimal_to_clean_f64(state.prev_stock_value),
    ));
    state.qty_after_transaction = qty_after;
    state.stock_value = rounded_stock_value;
    state.prev_stock_value = rounded_stock_value;

    let sle_incoming_rate = if actual_qty < Decimal::ZERO {
        Decimal::ZERO
    } else {
        clean_zero(incoming_rate)
    };

    let empty_sentinel =
        ctx.valuation_method == ValuationMethod::Fifo && qty_after.is_zero();
    let stock_queue_json = match ctx.valuation_method {
        ValuationMethod::Fifo => serialize_stock_queue(&state.stock_queue, empty_sentinel),
        ValuationMethod::MovingAverage => "[]".to_string(),
    };

    Ok(SleValuationOutput {
        actual_qty: clean_zero(actual_qty),
        qty_after_transaction: qty_after,
        incoming_rate: sle_incoming_rate,
        outgoing_rate: Decimal::ZERO,
        valuation_rate: clean_zero(state.valuation_rate),
        stock_value: rounded_stock_value,
        stock_value_difference,
        stock_queue_json,
        consumed_unit_rate: clean_zero(consumed_unit_rate),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dec(s: &str) -> Decimal {
        Decimal::from_str(s).unwrap()
    }

    fn fifo_ctx() -> ValuationContext {
        ValuationContext {
            valuation_method: ValuationMethod::Fifo,
            currency_precision: 2,
            float_precision: 3,
            rounding_method: RoundingMethod::BankersLegacy,
        }
    }

    fn ma_ctx() -> ValuationContext {
        ValuationContext {
            valuation_method: ValuationMethod::MovingAverage,
            currency_precision: 2,
            float_precision: 3,
            rounding_method: RoundingMethod::BankersLegacy,
        }
    }

    #[test]
    fn fifo_multi_layer_consumption_and_queue_json() {
        let mut state = WarehouseValuationState::from_prev_sle(
            dec("10"),
            dec("13.00"),
            dec("130.00"),
            Some("[[3.0, 10.0], [4.0, 12.5], [3.0, 16.666667]]"),
        )
        .unwrap();

        // Consume 5 units: all 3 @ 10.0 (30.0) + 2 @ 12.5 (25.0) = 55.0 -> unit rate 11.0
        let out = process_outgoing(&mut state, dec("5"), fifo_ctx()).unwrap();
        assert_eq!(out.actual_qty, dec("-5"));
        assert_eq!(out.qty_after_transaction, dec("5"));
        assert_eq!(out.consumed_unit_rate, dec("11"));
        assert_eq!(out.stock_value, dec("75.00"));
        assert_eq!(out.stock_value_difference, dec("-55.00"));
        assert_eq!(out.incoming_rate, dec("0"));
        assert_eq!(out.outgoing_rate, dec("0"));
        assert_eq!(out.stock_queue_json, "[[2.0, 12.5], [3.0, 16.666667]]");
    }

    #[test]
    fn fifo_live_erpnext_rounding_parity_example() {
        let mut state = WarehouseValuationState::from_prev_sle(
            dec("984"),
            dec("29.106"),
            dec("28640.30"),
            Some("[[984.0, 29.106]]"),
        )
        .unwrap();

        let out = process_outgoing(&mut state, dec("2"), fifo_ctx()).unwrap();
        assert_eq!(out.consumed_unit_rate, dec("29.106"));
        assert_eq!(out.stock_value, dec("28582.09")); // 28640.30 - 58.212 = 28582.088 -> 28582.09
        assert_eq!(
            decimal_to_clean_f64(out.stock_value_difference).to_bits(),
            (28582.09_f64 - 28640.30_f64).to_bits()
        );
        assert_eq!(out.stock_queue_json, "[[982.0, 29.106]]");
    }

    #[test]
    fn fifo_issue_503_nine_place_tie_matches_erpnext_python_float() {
        let mut state = WarehouseValuationState::from_prev_sle(
            dec("500"),
            dec("15.9280046"),
            dec("7964.0023"),
            Some("[[14.0, 15.4565], [7.0, 15.735414], [479.0, 15.9446]]"),
        )
        .unwrap();

        let out1 = process_outgoing(&mut state, dec("14"), fifo_ctx()).unwrap();
        assert_eq!(out1.stock_value, dec("7747.61"));
        let out2 = process_outgoing(&mut state, dec("3"), fifo_ctx()).unwrap();
        assert_eq!(out2.stock_value, dec("7700.40"));
        let out3 = process_outgoing(&mut state, dec("3"), fifo_ctx()).unwrap();

        let python_float_rate = (7700.40_f64 - 3.0_f64 * 15.735414_f64) / 480.0_f64;
        assert_eq!(
            decimal_to_clean_f64(out3.valuation_rate).to_bits(),
            python_float_rate.to_bits()
        );
        assert_eq!(out3.stock_value, dec("7653.19"));
        assert_eq!(
            flt_python_decimal(out3.valuation_rate, Some(9), RoundingMethod::BankersLegacy),
            dec("15.944153662")
        );
    }

    #[test]
    fn fifo_exact_depletion_emits_zero_sentinel_and_zero_stock_value() {
        let mut state = WarehouseValuationState::from_prev_sle(
            dec("2"),
            dec("15.5"),
            dec("31.00"),
            Some("[[2.0, 15.5]]"),
        )
        .unwrap();

        let out = process_outgoing(&mut state, dec("2"), fifo_ctx()).unwrap();
        assert_eq!(out.qty_after_transaction, dec("0"));
        assert_eq!(out.stock_value, dec("0"));
        assert_eq!(out.stock_value_difference, dec("-31.00"));
        assert_eq!(out.stock_queue_json, "[[0, 15.5]]");
    }

    #[test]
    fn fifo_negative_stock_fails_closed() {
        let mut state = WarehouseValuationState::from_prev_sle(
            dec("2"),
            dec("10"),
            dec("20.00"),
            Some("[[2.0, 10.0]]"),
        )
        .unwrap();

        let err = process_outgoing(&mut state, dec("3"), fifo_ctx()).unwrap_err();
        assert_eq!(err, FallbackReason::NegativeStockOrZeroBalance);
    }

    #[test]
    fn fifo_incoming_merges_same_rate_and_appends_different_rate() {
        let mut state = WarehouseValuationState::from_prev_sle(
            dec("5"),
            dec("10"),
            dec("50.00"),
            Some("[[5.0, 10.0]]"),
        )
        .unwrap();

        let out1 = process_incoming(&mut state, dec("3"), dec("10"), fifo_ctx()).unwrap();
        assert_eq!(out1.qty_after_transaction, dec("8"));
        assert_eq!(out1.stock_value, dec("80.00"));
        assert_eq!(out1.stock_value_difference, dec("30.00"));
        assert_eq!(out1.stock_queue_json, "[[8.0, 10.0]]");

        let out2 = process_incoming(&mut state, dec("2"), dec("15"), fifo_ctx()).unwrap();
        assert_eq!(out2.qty_after_transaction, dec("10"));
        assert_eq!(out2.stock_value, dec("110.00"));
        assert_eq!(out2.stock_value_difference, dec("30.00"));
        assert_eq!(out2.stock_queue_json, "[[8.0, 10.0], [2.0, 15.0]]");
        assert_eq!(out2.valuation_rate, dec("11"));
    }

    #[test]
    fn duplicate_items_in_same_voucher_mutate_state_sequentially() {
        let mut state = WarehouseValuationState::from_prev_sle(
            dec("5"),
            dec("12"),
            dec("60.00"),
            Some("[[2.0, 10.0], [3.0, 13.333333]]"),
        )
        .unwrap();

        let r1 = process_outgoing(&mut state, dec("2"), fifo_ctx()).unwrap();
        assert_eq!(r1.consumed_unit_rate, dec("10"));
        assert_eq!(r1.stock_value_difference, dec("-20.00"));

        let r2 = process_outgoing(&mut state, dec("2"), fifo_ctx()).unwrap();
        assert_eq!(r2.consumed_unit_rate, dec("13.333333"));
        assert_eq!(r2.stock_value_difference, dec("-26.67"));
        assert_eq!(r2.qty_after_transaction, dec("1"));
        assert_eq!(r2.stock_value, dec("13.33"));
    }

    #[test]
    fn moving_average_incoming_and_outgoing() {
        let mut state = WarehouseValuationState::from_prev_sle(
            dec("10"),
            dec("20"),
            dec("200.00"),
            Some("[]"),
        )
        .unwrap();

        let in_out = process_incoming(&mut state, dec("10"), dec("30"), ma_ctx()).unwrap();
        assert_eq!(in_out.qty_after_transaction, dec("20"));
        assert_eq!(in_out.valuation_rate, dec("25"));
        assert_eq!(in_out.stock_value, dec("500.00"));
        assert_eq!(in_out.stock_value_difference, dec("300.00"));
        assert_eq!(in_out.stock_queue_json, "[]");

        let out_res = process_outgoing(&mut state, dec("4"), ma_ctx()).unwrap();
        assert_eq!(out_res.qty_after_transaction, dec("16"));
        assert_eq!(out_res.consumed_unit_rate, dec("25"));
        assert_eq!(out_res.stock_value, dec("400.00"));
        assert_eq!(out_res.stock_value_difference, dec("-100.00"));
    }

    #[test]
    fn exact_decimal_stock_value_diff_preserves_transfer_fifo_layer_coalescing() {
        let ctx = ValuationContext {
            valuation_method: ValuationMethod::Fifo,
            currency_precision: 2,
            float_precision: 2,
            rounding_method: RoundingMethod::Commercial,
        };
        let mut src = WarehouseValuationState::from_prev_sle(
            dec("7.5"),
            dec("22.5"),
            dec("168.75"),
            Some("[[7.5, 22.5]]"),
        )
        .unwrap();
        let mut dst = WarehouseValuationState::from_prev_sle(
            dec("3.5"),
            dec("22.5"),
            dec("78.75"),
            Some("[[3.5, 22.5]]"),
        )
        .unwrap();

        let out1 = process_outgoing(&mut src, dec("1.25"), ctx).unwrap();
        let rate1 = decimal_from_python_f64(
            decimal_to_clean_f64((-out1.stock_value_difference).round_dp(9)) / 1.25,
        );
        let in1 = process_incoming(&mut dst, dec("1.25"), rate1, ctx).unwrap();
        assert_eq!(in1.stock_queue_json, "[[3.5, 22.5], [1.25, 22.496000000000002]]");

        let mut src = WarehouseValuationState::from_prev_sle(
            out1.qty_after_transaction.round_dp(9),
            out1.valuation_rate.round_dp(9),
            out1.stock_value.round_dp(9),
            Some(&out1.stock_queue_json),
        )
        .unwrap();
        let mut dst = WarehouseValuationState::from_prev_sle(
            in1.qty_after_transaction.round_dp(9),
            in1.valuation_rate.round_dp(9),
            in1.stock_value.round_dp(9),
            Some(&in1.stock_queue_json),
        )
        .unwrap();

        let out2 = process_outgoing(&mut src, dec("1.25"), ctx).unwrap();
        assert_eq!(out2.stock_value_difference.round_dp(9), dec("-28.12"));
        let rate2 = decimal_from_python_f64(
            decimal_to_clean_f64((-out2.stock_value_difference).round_dp(9)) / 1.25,
        );
        let in2 = process_incoming(&mut dst, dec("1.25"), rate2, ctx).unwrap();
        assert_eq!(in2.stock_queue_json, "[[3.5, 22.5], [2.5, 22.496000000000002]]");

        let parsed = parse_stock_queue(Some("[[2.4589999999999996, 9.995], [2.0, 11.005]]")).unwrap();
        assert_eq!(
            serialize_stock_queue(&parsed, false),
            "[[2.4589999999999996, 9.995], [2.0, 11.005]]"
        );
    }

    #[test]
    fn randomized_multi_step_valuation_preserves_roundtrip_and_conservation() {
        let mut state_seed: u64 = 0x2026_1221_9e37_79b9;
        let mut next_u64 = || {
            state_seed ^= state_seed << 13;
            state_seed ^= state_seed >> 7;
            state_seed ^= state_seed << 17;
            state_seed
        };

        let qty_choices = [
            dec("0.125"),
            dec("0.25"),
            dec("0.333"),
            dec("0.5"),
            dec("1.0"),
            dec("1.25"),
            dec("1.5"),
        ];
        let rate_choices = [
            dec("9.995"),
            dec("11.005"),
            dec("13.33"),
            dec("17.345"),
            dec("22.5"),
            dec("33.335"),
        ];
        let rounding_methods = [
            RoundingMethod::BankersLegacy,
            RoundingMethod::Bankers,
            RoundingMethod::Commercial,
        ];
        let valuation_methods = [ValuationMethod::Fifo, ValuationMethod::MovingAverage];

        for rm in rounding_methods {
            for vm in valuation_methods {
                let ctx = ValuationContext {
                    valuation_method: vm,
                    currency_precision: 2,
                    float_precision: 2,
                    rounding_method: rm,
                };
                let init_q1 = dec("12.5");
                let init_r1 = rate_choices[(next_u64() as usize) % rate_choices.len()];
                let init_v1 = flt_python_decimal(init_q1 * init_r1, Some(2), rm);
                let init_q2 = dec("5.0");
                let init_r2 = rate_choices[(next_u64() as usize) % rate_choices.len()];
                let init_v2 = flt_python_decimal(init_q2 * init_r2, Some(2), rm);

                let init_queue_1 = match vm {
                    ValuationMethod::Fifo => serialize_stock_queue(&[FifoLayer::new(init_q1, init_r1)], false),
                    ValuationMethod::MovingAverage => "[]".to_string(),
                };
                let init_queue_2 = match vm {
                    ValuationMethod::Fifo => serialize_stock_queue(&[FifoLayer::new(init_q2, init_r2)], false),
                    ValuationMethod::MovingAverage => "[]".to_string(),
                };

                let mut wh1 = WarehouseValuationState::from_prev_sle(
                    init_q1,
                    init_r1,
                    init_v1,
                    Some(&init_queue_1),
                )
                .unwrap();
                let mut wh2 = WarehouseValuationState::from_prev_sle(
                    init_q2,
                    init_r2,
                    init_v2,
                    Some(&init_queue_2),
                )
                .unwrap();

                for _step in 0..50 {
                    let op = next_u64() % 3;
                    let q = qty_choices[(next_u64() as usize) % qty_choices.len()];
                    match op {
                        0 => {
                            let r = rate_choices[(next_u64() as usize) % rate_choices.len()];
                            let out = process_incoming(&mut wh1, q, r, ctx).unwrap();
                            assert!(out.qty_after_transaction >= Decimal::ZERO);
                            assert!(out.stock_value >= Decimal::ZERO);
                            if vm == ValuationMethod::Fifo {
                                let reparsed = parse_stock_queue(Some(&out.stock_queue_json)).unwrap();
                                assert_eq!(
                                    serialize_stock_queue(&reparsed, out.qty_after_transaction.is_zero()),
                                    out.stock_queue_json
                                );
                            }
                            wh1 = WarehouseValuationState::from_prev_sle(
                                out.qty_after_transaction.round_dp(9),
                                out.valuation_rate.round_dp(9),
                                out.stock_value.round_dp(9),
                                Some(&out.stock_queue_json),
                            )
                            .unwrap();
                        }
                        1 => {
                            if wh1.qty_after_transaction >= q {
                                if let Ok(out) = process_outgoing(&mut wh1, q, ctx) {
                                    assert!(out.qty_after_transaction >= Decimal::ZERO);
                                    assert!(out.stock_value >= Decimal::ZERO);
                                    if out.qty_after_transaction.is_zero() {
                                        assert!(out.stock_value.is_zero());
                                    }
                                    if vm == ValuationMethod::Fifo {
                                        let reparsed = parse_stock_queue(Some(&out.stock_queue_json)).unwrap();
                                        assert_eq!(
                                            serialize_stock_queue(&reparsed, out.qty_after_transaction.is_zero()),
                                            out.stock_queue_json
                                        );
                                    }
                                    wh1 = WarehouseValuationState::from_prev_sle(
                                        out.qty_after_transaction.round_dp(9),
                                        out.valuation_rate.round_dp(9),
                                        out.stock_value.round_dp(9),
                                        Some(&out.stock_queue_json),
                                    )
                                    .unwrap();
                                }
                            }
                        }
                        _ => {
                            if wh1.qty_after_transaction >= q {
                                if let Ok(out_leg) = process_outgoing(&mut wh1, q, ctx) {
                                    let outward_val = (-out_leg.stock_value_difference).round_dp(9);
                                    let in_rate = decimal_from_python_f64(
                                        decimal_to_clean_f64(outward_val) / decimal_to_clean_f64(q),
                                    );
                                    let in_leg = process_incoming(&mut wh2, q, in_rate, ctx).unwrap();
                                    let net_diff = (out_leg.stock_value_difference + in_leg.stock_value_difference).abs();
                                    assert!(net_diff <= dec("0.02"), "transfer residual exceeded 2 cents: {net_diff}");
                                    if vm == ValuationMethod::Fifo {
                                        let reparsed_in = parse_stock_queue(Some(&in_leg.stock_queue_json)).unwrap();
                                        assert_eq!(
                                            serialize_stock_queue(&reparsed_in, in_leg.qty_after_transaction.is_zero()),
                                            in_leg.stock_queue_json
                                        );
                                    }
                                    wh1 = WarehouseValuationState::from_prev_sle(
                                        out_leg.qty_after_transaction.round_dp(9),
                                        out_leg.valuation_rate.round_dp(9),
                                        out_leg.stock_value.round_dp(9),
                                        Some(&out_leg.stock_queue_json),
                                    )
                                    .unwrap();
                                    wh2 = WarehouseValuationState::from_prev_sle(
                                        in_leg.qty_after_transaction.round_dp(9),
                                        in_leg.valuation_rate.round_dp(9),
                                        in_leg.stock_value.round_dp(9),
                                        Some(&in_leg.stock_queue_json),
                                    )
                                    .unwrap();
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}
