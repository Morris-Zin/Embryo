use super::*;

const ITEM: &[&str] = &["Item"];
const PARTIES: &[&str] = &["Customer", "Supplier"];
const RESTRICTED_MASTERS: &[&str] = &["Item", "Customer", "Supplier"];
const COMPANY_QUERY: &str = "erpnext.stock.doctype.company_restriction.company_restriction.company_query";
const DEFAULTS: &str = "item_defaults";

pub(super) const RULES: &[Rule] = &[
    rule(RESTRICTED_MASTERS, "", "allowed_companies", |_| custom(COMPANY_QUERY, Value::Null)),
    rule(RESTRICTED_MASTERS, "allowed_companies", "company", |_| custom(COMPANY_QUERY, Value::Null)),
    rule(PARTIES, "", "default_bank_account", |_| filtered(json!({"is_company_account": 1}))),
    rule(PARTIES, "portal_users", "user", |_| filtered(json!({"ignore_user_type": true}))),
    rule(&["Customer"], "", "default_price_list", |_| filtered(json!({"selling": 1}))),
    rule(&["Supplier"], "", "default_price_list", |_| filtered(json!({"buying": 1}))),
    rule(&["Customer"], "", "customer_group", |_| leaf()),
    rule(&["Customer"], "", "territory", |_| leaf()),
    rule(ITEM, DEFAULTS, "expense_account", |c| custom(
        "erpnext.controllers.queries.get_expense_account", json!({"company": c.row["company"]}),
    )),
    rule(ITEM, DEFAULTS, "income_account", |c| custom(
        "erpnext.controllers.queries.get_income_account", json!({"company": c.row["company"]}),
    )),
    rule(ITEM, DEFAULTS, "default_inventory_account", |c| item_default(c, "account_type", json!("Stock"))),
    rule(ITEM, DEFAULTS, "default_discount_account", |c| item_default(c, "report_type", json!("Profit and Loss"))),
    rule(ITEM, DEFAULTS, "buying_cost_center", row_company_leaf),
    rule(ITEM, DEFAULTS, "selling_cost_center", row_company_leaf),
    rule(ITEM, DEFAULTS, "deferred_revenue_account", |c| item_default(c, "root_type", json!("Liability"))),
    rule(ITEM, DEFAULTS, "deferred_expense_account", |c| item_default(c, "root_type", json!("Asset"))),
    rule(ITEM, DEFAULTS, "default_provisional_account", |c| item_default(c, "root_type", json!(["in", ["Liability", "Asset"]]))),
    rule(ITEM, DEFAULTS, "purchase_expense_account", expense),
    rule(ITEM, DEFAULTS, "purchase_expense_contra_account", expense),
    rule(ITEM, DEFAULTS, "expenses_added_to_stock_account", expense),
    rule(ITEM, DEFAULTS, "expenses_added_to_stock_contra_account", expense),
    rule(ITEM, DEFAULTS, "default_cogs_account", expense),
    rule(ITEM, "taxes", "tax_type", |c| {
        if c.target != "Account" {
            return filtered(Value::Null);
        }
        filtered(json!([
            ["Account", "account_type", "in", "Tax, Chargeable, Income Account, Expense Account"],
            ["Account", "docstatus", "!=", 2],
        ]))
    }),
];

fn leaf() -> Query {
    filtered(json!({"is_group": 0}))
}

fn row_company_leaf(c: &Context<'_>) -> Query {
    filtered(json!({"is_group": 0, "company": c.row["company"]}))
}

fn item_default(c: &Context<'_>, field: &str, value: Value) -> Query {
    let mut filters = json!({"company": c.row["company"], "is_group": 0});
    filters[field] = value;
    filtered(filters)
}

fn expense(c: &Context<'_>) -> Query {
    item_default(c, "root_type", json!("Expense"))
}
