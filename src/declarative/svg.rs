//! SVG is source data, never a path or browser document. GPUI's usvg image
//! resolver otherwise opens local `href` files while parsing an image.

use anyhow::{Result, bail};

// A moderate accepted SVG already owns the XML tree needed to resolve
// dimensions. Keep that scalar result rather than parsing the document again
// on first preparation, while leaving tiny validation-only icons cheap.
const ASPECT_CACHE_MIN_BYTES: usize = 4 * 1024;

pub fn validate(source: &str) -> Result<()> {
    validated_document(source).map(|_| ())
}

pub(super) fn validate_and_record_aspect(source: &super::widget::SvgSource) -> Result<()> {
    let document = validated_document(source.as_str())?;
    if source.len() >= ASPECT_CACHE_MIN_BYTES {
        source.remember_intrinsic_aspect(|| root_aspect(document.root_element()));
    }
    Ok(())
}

fn validated_document(source: &str) -> Result<roxmltree::Document<'_>> {
    if source.len() > 1024 * 1024 {
        bail!("svg source exceeds 1 MiB");
    }
    let document = roxmltree::Document::parse(source)?;
    let root = document.root_element();
    if root.tag_name().name() != "svg" {
        bail!("svg source needs an svg root element");
    }
    for node in root.descendants().filter(|node| node.is_element()) {
        if matches!(node.tag_name().name(), "foreignObject" | "script") {
            bail!("svg supports native drawing elements, not HTML or scripts");
        }
        for attribute in node.attributes() {
            if attribute.name() == "href" && !attribute.value().trim_start().starts_with('#') {
                bail!("svg references must be local #fragments; external assets are not loaded");
            }
        }
    }
    Ok(document)
}

pub(crate) fn intrinsic_aspect(source: &str) -> Option<f64> {
    let document = roxmltree::Document::parse(source).ok()?;
    root_aspect(document.root_element())
}

fn root_aspect(root: roxmltree::Node<'_, '_>) -> Option<f64> {
    if let (Some(width), Some(height)) = (
        root.attribute("width").and_then(physical_length),
        root.attribute("height").and_then(physical_length),
    ) {
        return Some(width / height);
    }
    let mut parts = root
        .attribute("viewBox")?
        .split(|ch: char| ch.is_whitespace() || ch == ',')
        .filter(|part| !part.is_empty());
    let mut values = [0.; 4];
    for value in &mut values {
        *value = parts.next()?.parse::<f64>().ok()?;
    }
    if parts.next().is_none()
        && values.iter().all(|value| value.is_finite())
        && values[2] > 0.
        && values[3] > 0.
    {
        Some(values[2] / values[3])
    } else {
        None
    }
}

fn physical_length(value: &str) -> Option<f64> {
    let value = value.trim();
    let units = [
        ("px", 1.),
        ("in", 96.),
        ("cm", 96. / 2.54),
        ("mm", 96. / 25.4),
        ("pt", 96. / 72.),
        ("pc", 16.),
        ("Q", 96. / 101.6),
    ];
    let (number, factor) = units
        .iter()
        .find_map(|(unit, factor)| value.strip_suffix(unit).map(|number| (number, *factor)))
        .unwrap_or((value, 1.));
    let length = number.trim().parse::<f64>().ok()? * factor;
    (length.is_finite() && length > 0.).then_some(length)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn physical_lengths_convert_absolute_units_and_reject_relative_lengths() {
        for value in [
            "96", "96px", "1in", "2.54cm", "25.4mm", "72pt", "6pc", "101.6Q",
        ] {
            let pixels = physical_length(value).unwrap();
            assert!((pixels - 96.).abs() < 1e-10, "{value}: {pixels}");
        }
        for value in ["", "0", "-1px", "NaN", "inf", "100%", "1em", "1rem"] {
            assert_eq!(physical_length(value), None, "{value}");
        }
    }

    #[test]
    fn moderate_svg_records_the_validated_aspect_but_rejects_the_same_bad_sources() {
        use super::super::widget::SvgSource;
        for (attributes, expected) in [
            ("viewBox=\"0,0,20,10\"", Some(2.)),
            ("viewBox=\"0 0 30 10 extra\"", None),
            ("viewBox=\"0 0 NaN 10\"", None),
            ("viewBox=\"0 0 30\"", None),
            ("viewBox=\"0 0 30 0\"", None),
            (
                "width=\"2in\" height=\"96px\" viewBox=\"0 0 1 1\"",
                Some(2.),
            ),
        ] {
            let text = format!("<svg {attributes}>{}</svg>", "<g/>".repeat(1200));
            assert!((ASPECT_CACHE_MIN_BYTES..32 * 1024).contains(&text.len()));
            let source = SvgSource::from(text.clone());
            validate_and_record_aspect(&source).unwrap();
            source.remember_intrinsic_aspect(|| panic!("validated aspect must already exist"));
            assert_eq!(source.intrinsic_aspect(), expected);
            assert_eq!(intrinsic_aspect(&text), expected);
        }
        let bad = SvgSource::from(format!("<svg><script/>{}</svg>", "<g/>".repeat(1200)));
        assert!(validate_and_record_aspect(&bad).is_err());
    }

    #[test]
    fn aspect_memo_is_not_a_validation_result_or_part_of_the_source_key() {
        use super::super::widget::SvgSource;
        use std::collections::HashMap;

        let xml = format!(
            r#"<svg width="100%" viewBox="0,0,20,10">{}</svg>"#,
            "<g/>".repeat(9_000)
        );
        let source = SvgSource::from(xml.clone());
        let independent = SvgSource::from(xml.clone());
        validate_and_record_aspect(&source).unwrap();
        assert_eq!(source.intrinsic_aspect(), Some(2.));
        assert_eq!(source, independent);
        let mut sources = HashMap::new();
        sources.insert(source, 1);
        assert_eq!(sources.get(xml.as_str()), Some(&1));

        let rejected = SvgSource::from("<svg><foreignObject/></svg>".to_owned());
        // Even pre-populated metadata must never replace document validation.
        rejected.remember_intrinsic_aspect(|| Some(2.));
        assert_eq!(
            validate_and_record_aspect(&rejected).unwrap_err().to_string(),
            validate(rejected.as_str()).unwrap_err().to_string(),
        );
    }

    #[test]
    fn accepts_local_paint_references_but_never_opens_href_files() {
        validate(r##"<svg xmlns="http://www.w3.org/2000/svg"><defs><path id="p" d="M0 0"/></defs><use href="#p"/></svg>"##).unwrap();
        for source in [
            r#"<svg><image href="/tmp/private.png"/></svg>"#,
            r#"<svg xmlns:xlink="http://www.w3.org/1999/xlink"><image xlink:href="https://example.com/p.png"/></svg>"#,
            r#"<svg><image href="&#47;tmp/private.png"/></svg>"#,
            "<svg><foreignObject/></svg>",
            "<svg",
        ] {
            assert!(validate(source).is_err(), "{source}");
        }
    }
}
