use khitmee_posting_kernel::{
    project_sale, project_transfer, InventoryReceipt, InventoryRequest, Opening, PostingError,
    Receipt, ResolvedSaleLine, ResolvedTransferLine, Sale, SaleProjection, Store, TransferMovement,
};
use serde::de::DeserializeOwned;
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
    SaleProjected(SaleProjection),
    TransferProjected(Vec<TransferMovement>),
    InventoryCommitted(InventoryReceipt),
    Rejected(&'static str),
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args_os().skip(1);
    let usage = "usage: khitmee-posting-kernel DATABASE|--project-sale|--project-transfer";
    let mode = args.next().ok_or(usage)?;
    if args.next().is_some() {
        return Err(usage.into());
    }
    if mode == "--project-transfer" {
        return serve(|lines: Vec<ResolvedTransferLine>| {
            project_transfer(lines).map(Response::TransferProjected)
        });
    }
    if mode == "--project-sale" {
        return serve(|lines: Vec<ResolvedSaleLine>| {
            project_sale(lines).map(Response::SaleProjected)
        });
    }
    let mut store = Store::open(mode)?;
    serve(|command| match command {
        Command::Seed(opening) => {
            store.seed(&opening)?;
            Ok(Response::Seeded)
        }
        Command::Sale(sale) => store.submit(&sale).map(Response::Committed),
        Command::Inventory(request) => store
            .post_inventory(&request)
            .map(Response::InventoryCommitted),
    })
}

fn serve<T: DeserializeOwned>(
    mut handle: impl FnMut(T) -> Result<Response, PostingError>,
) -> Result<(), Box<dyn std::error::Error>> {
    let mut out = BufWriter::new(io::stdout().lock());
    for line in io::stdin().lock().lines() {
        let result = handle(serde_json::from_str(&line?)?);
        let response = match result {
            Ok(response) => response,
            Err(PostingError::InvalidInput) => Response::Rejected("invalid_input"),
            Err(PostingError::AccessDenied) => Response::Rejected("access_denied"),
            Err(PostingError::IdempotencyConflict) => Response::Rejected("idempotency_conflict"),
            Err(PostingError::OutOfScope(_)) => Response::Rejected("out_of_scope"),
            Err(PostingError::InsufficientStock(_)) => Response::Rejected("insufficient_stock"),
            Err(PostingError::Overflow) => Response::Rejected("amount_overflow"),
            Err(PostingError::InventoryState) => Response::Rejected("invalid_inventory_state"),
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
