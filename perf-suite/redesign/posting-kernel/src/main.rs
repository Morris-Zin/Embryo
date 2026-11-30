use khitmee_posting_kernel::{
    InventoryReceipt, InventoryRequest, Opening, PostingError, Receipt, Sale, Store,
};
use serde::{Deserialize, Serialize};
use std::io::{self, BufRead, BufWriter, Write};

#[derive(Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
enum Command {
    Seed(Opening),
    Sale(Sale),
    Inventory(InventoryRequest),
}

#[derive(Serialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
enum Response {
    Seeded,
    Committed(Receipt),
    InventoryCommitted(InventoryReceipt),
    Rejected(&'static str),
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args_os().skip(1);
    let database = args
        .next()
        .ok_or("usage: khitmee-posting-kernel DATABASE")?;
    if args.next().is_some() {
        return Err("usage: khitmee-posting-kernel DATABASE".into());
    }
    let mut store = Store::open(database)?;
    let mut out = BufWriter::new(io::stdout().lock());
    for line in io::stdin().lock().lines() {
        let result = match serde_json::from_str(&line?)? {
            Command::Seed(opening) => {
                store.seed(&opening)?;
                Ok(Response::Seeded)
            }
            Command::Sale(sale) => store.submit(&sale).map(Response::Committed),
            Command::Inventory(request) => store
                .post_inventory(&request)
                .map(Response::InventoryCommitted),
        };
        let response = match result {
            Ok(response) => response,
            Err(PostingError::InvalidInput) => Response::Rejected("invalid_input"),
            Err(PostingError::AccessDenied) => Response::Rejected("access_denied"),
            Err(PostingError::IdempotencyConflict) => Response::Rejected("idempotency_conflict"),
            Err(PostingError::OutOfScope(_)) => Response::Rejected("out_of_scope"),
            Err(PostingError::InsufficientStock(_)) => Response::Rejected("insufficient_stock"),
            Err(PostingError::Overflow) => Response::Rejected("amount_overflow"),
            Err(PostingError::InvalidReceipt) => Response::Rejected("invalid_purchase_receipt"),
            Err(PostingError::AlreadyBilled) => {
                Response::Rejected("purchase_receipt_already_billed")
            }
            Err(error) => return Err(error.into()),
        };
        serde_json::to_writer(&mut out, &response)?;
        writeln!(out)?;
        out.flush()?;
    }
    Ok(())
}
