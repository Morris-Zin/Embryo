// Khitmee Desktop native Frappe rendering engine.
#![allow(dead_code)]

/// Canonical screen route mapping for `AppWindow.current-screen`.
///
/// Screen IDs are shared across all shards:
/// - `0` / `4`: Counter Sales
/// - `1`: Counter Stock Transfer
/// - `2`: Legacy Invoice List
/// - `3`: Legacy Invoice Detail
/// - `5`: `FrappeListView`
/// - `6`: `FrappeFormView`
/// - `7`: `FrappeTreeView`
/// - `8`: `FrappeLoginView` (`shard-1-workspace`)
/// - `9`: `FrappeWorkspaceView` (`shard-1-workspace`)
/// - `10`: `FrappeReportView` (`shard-2-reports`)
/// - `11`: `FrappeDashboardView` (`shard-4-views`)
/// - `12`: `FrappeKanbanView` (`shard-4-views`)
/// - `13`: `FrappeCalendarView` (`shard-4-views`)
/// - `14`: `FrappePrintPreviewView` (`shard-4-views`)
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DesktopRoute {
    CounterSales,
    CounterTransfer,
    LegacyInvoiceList,
    LegacyInvoiceDetail,
    FrappeList(String),
    FrappeForm { doctype: String, name: String },
    FrappeTree(String),
    Login,
    Workspace(String),
    Report(String),
    Dashboard(String),
    Kanban { doctype: String, board: String },
    Calendar(String),
    PrintPreview { doctype: String, name: String },
}

impl DesktopRoute {
    pub fn screen_id(&self) -> i32 {
        match self {
            Self::CounterSales => 0,
            Self::CounterTransfer => 1,
            Self::LegacyInvoiceList => 2,
            Self::LegacyInvoiceDetail => 3,
            Self::FrappeList(_) => 5,
            Self::FrappeForm { .. } => 6,
            Self::FrappeTree(_) => 7,
            Self::Login => 8,
            Self::Workspace(_) => 9,
            Self::Report(_) => 10,
            Self::Dashboard(_) => 11,
            Self::Kanban { .. } => 12,
            Self::Calendar(_) => 13,
            Self::PrintPreview { .. } => 14,
        }
    }

    pub fn is_frappe_screen(screen_id: i32) -> bool {
        matches!(screen_id, 5..=14)
    }

    pub fn from_screen_id(screen_id: i32) -> Option<Self> {
        match screen_id {
            0 | 4 => Some(Self::CounterSales),
            1 => Some(Self::CounterTransfer),
            2 => Some(Self::LegacyInvoiceList),
            3 => Some(Self::LegacyInvoiceDetail),
            5 => Some(Self::FrappeList(String::new())),
            6 => Some(Self::FrappeForm {
                doctype: String::new(),
                name: String::new(),
            }),
            7 => Some(Self::FrappeTree(String::new())),
            8 => Some(Self::Login),
            9 => Some(Self::Workspace(String::new())),
            10 => Some(Self::Report(String::new())),
            11 => Some(Self::Dashboard(String::new())),
            12 => Some(Self::Kanban {
                doctype: String::new(),
                board: String::new(),
            }),
            13 => Some(Self::Calendar(String::new())),
            14 => Some(Self::PrintPreview {
                doctype: String::new(),
                name: String::new(),
            }),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::DesktopRoute;

    #[test]
    fn screen_ids_match_shard_contract() {
        assert_eq!(DesktopRoute::CounterSales.screen_id(), 0);
        assert_eq!(DesktopRoute::CounterTransfer.screen_id(), 1);
        assert_eq!(DesktopRoute::LegacyInvoiceList.screen_id(), 2);
        assert_eq!(DesktopRoute::LegacyInvoiceDetail.screen_id(), 3);
        assert_eq!(DesktopRoute::FrappeList("Item".into()).screen_id(), 5);
        assert_eq!(
            DesktopRoute::FrappeForm {
                doctype: "Item".into(),
                name: "ITEM-001".into()
            }
            .screen_id(),
            6
        );
        assert_eq!(DesktopRoute::FrappeTree("Account".into()).screen_id(), 7);
        assert_eq!(DesktopRoute::Login.screen_id(), 8);
        assert_eq!(DesktopRoute::Workspace("Home".into()).screen_id(), 9);
        assert_eq!(DesktopRoute::Report("General Ledger".into()).screen_id(), 10);
        assert_eq!(DesktopRoute::Dashboard("Accounts".into()).screen_id(), 11);
        assert_eq!(
            DesktopRoute::Kanban {
                doctype: "Task".into(),
                board: "Default".into()
            }
            .screen_id(),
            12
        );
        assert_eq!(DesktopRoute::Calendar("Event".into()).screen_id(), 13);
        assert_eq!(
            DesktopRoute::PrintPreview {
                doctype: "Item".into(),
                name: "ITEM-001".into()
            }
            .screen_id(),
            14
        );
    }

    #[test]
    fn roundtrips_known_screen_ids() {
        for id in [0, 1, 2, 3, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14] {
            let route = DesktopRoute::from_screen_id(id).expect("known screen id");
            assert_eq!(route.screen_id(), id);
        }
        assert_eq!(DesktopRoute::from_screen_id(4), Some(DesktopRoute::CounterSales));
        assert_eq!(DesktopRoute::from_screen_id(99), None);
        assert!(!DesktopRoute::is_frappe_screen(0));
        assert!(DesktopRoute::is_frappe_screen(5));
        assert!(DesktopRoute::is_frappe_screen(14));
    }
}
