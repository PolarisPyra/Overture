//! SOAP 1.1 envelopes for UPnP actions.
//!
//! UPnP control points invoke actions by POSTing an envelope to a service's
//! `controlURL` with a `SOAPACTION: "<serviceType>#<action>"` header. Arguments are
//! sent as child elements of `<u:Action>` and must be XML-escaped; out arguments come
//! back as children of `<u:ActionResponse>`. Failures are reported as a `<s:Fault>`
//! with a `UPnPError` detail carrying an `errorCode`.

// Rust guideline compliant 2026-10-09

use std::collections::HashMap;
use std::fmt::Write as _;

use crate::error::{Error, Result};
use crate::http::Http;
use crate::xml::{Element, escape};

/// Builds the SOAP envelope invoking `action` of `service_type` with `args`, in order.
#[must_use]
pub fn envelope(service_type: &str, action: &str, args: &[(&str, &str)]) -> String {
    let mut body = String::new();
    for (name, value) in args {
        let _ = write!(body, "<{name}>{}</{name}>", escape(value));
    }
    format!(
        concat!(
            r#"<?xml version="1.0" encoding="utf-8"?>"#,
            r#"<s:Envelope xmlns:s="http://schemas.xmlsoap.org/soap/envelope/""#,
            r#" s:encodingStyle="http://schemas.xmlsoap.org/soap/encoding/">"#,
            r#"<s:Body><u:{action} xmlns:u="{service}">{body}</u:{action}></s:Body></s:Envelope>"#
        ),
        action = action,
        service = escape(service_type),
        body = body
    )
}

/// The value of the `SOAPACTION` header for an action.
#[must_use]
pub fn soap_action(service_type: &str, action: &str) -> String {
    format!("\"{service_type}#{action}\"")
}

/// Parses a SOAP response into its out arguments, or the fault it carries.
///
/// # Errors
///
/// Returns a SOAP-fault error (see [`Error::upnp_error_code`]) when the body holds a
/// `Fault`, and an XML error when the document is malformed or lacks the
/// `<ActionResponse>` element.
pub fn parse_response(xml: &str, action: &str) -> Result<HashMap<String, String>> {
    let root = Element::parse(xml)?;
    let body = root
        .find("Body")
        .ok_or_else(|| Error::xml("SOAP envelope has no Body"))?;
    if let Some(fault) = body.find("Fault") {
        let code = fault
            .find("errorCode")
            .and_then(|c| c.text.trim().parse().ok());
        let description = fault
            .find("errorDescription")
            .map(|d| d.text.trim().to_owned())
            .filter(|d| !d.is_empty())
            .or_else(|| fault.child_text("faultstring").map(str::to_owned))
            .unwrap_or_else(|| "unknown fault".to_owned());
        return Err(Error::soap(code, description));
    }
    let expected = format!("{action}Response");
    let response = body
        .children
        .iter()
        .find(|c| c.name == expected)
        .ok_or_else(|| Error::xml(format!("SOAP body has no {expected}")))?;
    Ok(response
        .children
        .iter()
        .map(|c| (c.name.clone(), c.text.clone()))
        .collect())
}

/// Invokes a UPnP action and returns its out arguments.
pub(crate) fn call(
    http: &Http,
    control_url: &str,
    service_type: &str,
    action: &str,
    args: &[(&str, &str)],
) -> Result<HashMap<String, String>> {
    let body = envelope(service_type, action, args);
    let header = soap_action(service_type, action);
    let (status, text) = http.post(
        control_url,
        &[
            ("Content-Type", "text/xml; charset=\"utf-8\""),
            ("SOAPACTION", &header),
        ],
        &body,
    )?;
    if status != 200 && status != 500 {
        return Err(Error::status(status));
    }
    // Faults arrive with status 500 and are surfaced by the parser; a 500 without a
    // parseable fault is reported as the HTTP status.
    match parse_response(&text, action) {
        Err(e) if status == 500 && !e.is_soap_fault() => Err(Error::status(status)),
        other => other,
    }
}
