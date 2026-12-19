//! ZeroTier networks, as ZeroTier One's local service reports them (`GET /network`).
//!
//! Joining is the only choice the user makes; addresses and routes come from the network's
//! controller. So the check happens after joining: if the controller hands out a route over
//! the USB link to the host, Sidecar leaves the network again at once.

use serde_json::{json, Value};

use crate::cidr::Cidr;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ZtNetwork {
    pub id: String,
    pub name: String,
    /// `OK`, `REQUESTING_CONFIGURATION`, `ACCESS_DENIED`, `NOT_FOUND`, `PORT_ERROR`, ...
    pub status: String,
    pub allow_default: bool,
    pub assigned: Vec<Cidr>,
    pub routes: Vec<Cidr>,
}

impl ZtNetwork {
    pub fn from_json(v: &Value) -> Option<Self> {
        let s = |k: &str| v.get(k).and_then(Value::as_str).unwrap_or("").to_string();
        let cidrs = |k: &str, field: Option<&str>| -> Vec<Cidr> {
            v.get(k)
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(|e| match field {
                            Some(f) => e.get(f).and_then(Value::as_str),
                            None => e.as_str(),
                        })
                        .filter_map(|t| t.parse().ok())
                        .collect()
                })
                .unwrap_or_default()
        };
        let id = if s("id").is_empty() {
            s("nwid")
        } else {
            s("id")
        };
        if id.is_empty() {
            return None;
        }
        Some(ZtNetwork {
            id,
            name: s("name"),
            status: s("status"),
            allow_default: v.get("allowDefault").and_then(Value::as_bool) == Some(true),
            assigned: cidrs("assignedAddresses", None),
            routes: cidrs("routes", Some("target")),
        })
    }

    pub fn connected(&self) -> bool {
        self.status == "OK"
    }

    /// A line for the dashboard.
    pub fn detail(&self, node_address: Option<&str>) -> String {
        let label = if self.name.is_empty() {
            self.id.clone()
        } else {
            format!("{} ({})", self.name, self.id)
        };
        match self.status.as_str() {
            "OK" => label,
            "ACCESS_DENIED" => match node_address {
                Some(a) => format!(
                    "{label}: waiting for approval. Authorize device {a} in the network's admin page."
                ),
                None => format!("{label}: waiting for approval in the network's admin page"),
            },
            "REQUESTING_CONFIGURATION" => format!("{label}: connecting"),
            "NOT_FOUND" => format!("{label}: no such network"),
            other => format!("{label}: {other}"),
        }
    }

    /// The first route or address that would cover the USB link, if any. A default route
    /// only takes effect with `allowDefault`, and then on-link routes still win.
    pub fn conflict(&self, protected: &[Cidr]) -> Option<(Cidr, Cidr)> {
        self.routes
            .iter()
            .chain(&self.assigned)
            .filter(|c| !c.is_default_route())
            .find_map(|c| protected.iter().find(|p| c.overlaps(p)).map(|p| (*c, *p)))
    }
}

/// Body for `POST /network/<id>`: manage addresses and routes, but no global or DNS
/// overrides, and a default route only when asked.
pub fn join_body(allow_default: bool) -> Value {
    json!({
        "allowManaged": true,
        "allowGlobal": false,
        "allowDefault": allow_default,
        "allowDNS": false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn usb() -> Vec<Cidr> {
        vec!["10.12.194.0/28".parse().unwrap()]
    }

    fn net(routes: &[&str], status: &str) -> ZtNetwork {
        ZtNetwork::from_json(&json!({
            "id": "8056c2e21c000001", "name": "home", "status": status, "allowDefault": false,
            "assignedAddresses": ["10.147.17.5/24"],
            "routes": routes.iter().map(|r| json!({"target": r, "via": null})).collect::<Vec<_>>(),
        }))
        .unwrap()
    }

    #[test]
    fn parse_and_detail() {
        let n = net(&["10.147.17.0/24"], "OK");
        assert!(n.connected());
        assert_eq!(n.assigned, vec!["10.147.17.5/24".parse().unwrap()]);
        assert_eq!(n.detail(None), "home (8056c2e21c000001)");
        let d = net(&[], "ACCESS_DENIED").detail(Some("a1b2c3d4e5"));
        assert!(d.contains("a1b2c3d4e5") && d.contains("approval"), "{d}");
        assert!(ZtNetwork::from_json(&json!({})).is_none());
    }

    #[test]
    fn conflicts() {
        assert_eq!(
            net(&["10.147.17.0/24", "0.0.0.0/0"], "OK").conflict(&usb()),
            None
        );
        let (route, _) = net(&["10.0.0.0/8"], "OK").conflict(&usb()).unwrap();
        assert_eq!(route, "10.0.0.0/8".parse().unwrap());
    }

    #[test]
    fn body() {
        let b = join_body(false);
        assert_eq!(b["allowDefault"], false);
        assert_eq!(b["allowDNS"], false);
        assert_eq!(join_body(true)["allowDefault"], true);
    }
}
