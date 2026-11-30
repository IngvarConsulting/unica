//! Typed structures nested in item properties.
use super::*;
use unica_forms::item_properties::{
    ChoiceLink, ChoiceListItem, ChoiceParameter, ChoiceValue, ItemFont, ItemPeriod, ItemPicture,
    ItemRoleFlag, ItemRoleOverride, TypedValue,
};
use unica_metadata::{metadata_decimal_shape, metadata_xs_datetime_is_valid};

const TYPE: &[(Option<&str>, &str)] = &[(Some(XSI), "type")];
const NAME: &[(Option<&str>, &str)] = &[(None, "name")];

fn decimal(raw: &str) -> Read<String> {
    let raw = xml_trim(raw);
    if metadata_decimal_shape(raw).is_none() {
        return Err("invalid decimal");
    }
    Ok(raw.to_owned())
}

fn date(value: &str) -> Read<String> {
    let value = xml_trim(value);
    metadata_xs_datetime_is_valid(value)
        .then(|| value.to_owned())
        .ok_or("invalid dateTime")
}

pub(super) fn bound(node: Node<'_, '_>) -> Read<TypedValue> {
    match typed_as(node)? {
        (XS, "decimal") => Ok(TypedValue::Decimal(decimal(&leaf(node, TYPE)?)?)),
        (XS, "string") => Ok(TypedValue::String(leaf(node, TYPE)?)),
        _ => Err("unsupported boundary type"),
    }
}

fn choice_value(node: Node<'_, '_>, allow_array: bool) -> Read<ChoiceValue> {
    if typed_as(node)? != (FORM, "FormChoiceListDesTimeValue") {
        return Err("expected FormChoiceListDesTimeValue");
    }
    let fields = record(children(node, TYPE)?, FORM, &["Presentation", "Value"])?;
    let value = *fields.get("Value").ok_or("missing choice value")?;
    let presentation = fields
        .get("Presentation")
        .copied()
        .map(localized)
        .transpose()?
        .flatten();
    let value = if is_nil(value) {
        TypedValue::Nil
    } else {
        match typed_as(value)? {
            (XS, "string") => TypedValue::String(leaf(value, TYPE)?),
            (XS, "boolean") => TypedValue::Boolean(flag(&leaf(value, TYPE)?)?),
            (XS, "decimal") => TypedValue::Decimal(decimal(&leaf(value, TYPE)?)?),
            (XS, "dateTime") => TypedValue::DateTime(date(&leaf(value, TYPE)?)?),
            (XR, "DesignTimeRef") => TypedValue::DesignTimeRef(leaf(value, TYPE)?),
            (CORE, "FixedArray") if allow_array => TypedValue::FixedArray(
                children(value, TYPE)?
                    .map(|member| {
                        if !member.has_tag_name((CORE, "Value")) {
                            return Err("unexpected FixedArray member");
                        }
                        choice_value(member, false)
                    })
                    .collect::<Read<_>>()?,
            ),
            _ => return Err("unsupported choice value type"),
        }
    };
    Ok(ChoiceValue {
        presentation,
        value,
    })
}

fn read_items<T>(
    node: Node<'_, '_>,
    namespace: &str,
    item: &str,
    decode: impl Fn(Node<'_, '_>) -> Read<T>,
    limits: &mut Vec<String>,
) -> Read<Option<Vec<T>>> {
    let mut values = Vec::new();
    let mut bad = false;
    for (index, child) in children(node, &[])?.enumerate() {
        let value = if child.has_tag_name((namespace, item)) {
            decode(child)
        } else {
            Err("unexpected collection member")
        };
        match value {
            Ok(value) => values.push(value),
            Err(reason) => {
                if !bad {
                    limits.push(format!(
                        "{} is incomplete: entry {}: {reason}",
                        node.tag_name().name(),
                        index + 1
                    ));
                }
                bad = true;
            }
        }
    }
    Ok((!bad || !values.is_empty()).then_some(values))
}

pub(super) fn choice_list(
    node: Node<'_, '_>,
    limits: &mut Vec<String>,
) -> Read<Option<Vec<ChoiceListItem>>> {
    read_items(
        node,
        XR,
        "Item",
        |item| {
            let fields = record(
                children(item, &[])?,
                XR,
                &["Value", "Presentation", "CheckState"],
            )?;
            let value = choice_value(
                *fields.get("Value").ok_or("missing choice list value")?,
                true,
            )?;
            let presentation = fields
                .get("Presentation")
                .copied()
                .map(|node| leaf(node, &[]))
                .transpose()?
                .filter(|text| !text.is_empty());
            let check_state = fields
                .get("CheckState")
                .copied()
                .map(|node| check_state(&leaf(node, &[])?))
                .transpose()?;
            Ok(ChoiceListItem {
                value,
                presentation,
                check_state,
            })
        },
        limits,
    )
}

fn check_state(raw: &str) -> Read<u8> {
    let value = decimal(raw)?;
    let (integer, fraction) = value.split_once('.').unwrap_or((&value, ""));
    integer
        .parse::<i8>()
        .ok()
        .filter(|state| (0..=2).contains(state) && fraction.bytes().all(|byte| byte == b'0'))
        .map(|state| state as u8)
        .ok_or("invalid check state")
}

pub(super) fn choice_links(
    node: Node<'_, '_>,
    limits: &mut Vec<String>,
) -> Read<Option<Vec<ChoiceLink>>> {
    read_items(
        node,
        XR,
        "Link",
        |link| {
            let mut data_paths = Vec::new();
            let mut named = Vec::new();
            for part in children(link, &[])? {
                if part.has_tag_name((XR, "DataPath")) {
                    if typed_as(part)? != (XS, "string") {
                        return Err("unsupported choice link path type");
                    }
                    data_paths.push(token(part, TYPE)?);
                } else {
                    named.push(part);
                }
            }
            if data_paths.is_empty() {
                return Err("missing choice link data path");
            }
            let fields = record(named.into_iter(), XR, &["Name", "ValueChange"])?;
            let name = token(*fields.get("Name").ok_or("missing choice link name")?, &[])?;
            let value_change = fields
                .get("ValueChange")
                .copied()
                .map(|field| {
                    let value = token(field, &[])?;
                    matches!(value.as_str(), "Clear" | "DontChange")
                        .then_some(value)
                        .ok_or("unsupported value change mode")
                })
                .transpose()?;
            Ok(ChoiceLink {
                name,
                data_paths,
                value_change,
            })
        },
        limits,
    )
}

pub(super) fn choice_parameters(
    node: Node<'_, '_>,
    limits: &mut Vec<String>,
) -> Read<Option<Vec<ChoiceParameter>>> {
    read_items(
        node,
        APP,
        "item",
        |item| {
            let fields = record(children(item, NAME)?, APP, &["value"])?;
            let name = nonempty(item.attribute("name").ok_or("missing parameter name")?)?;
            let node = *fields.get("value").ok_or("missing parameter value")?;
            let value = if is_nil(node) {
                None
            } else {
                Some(choice_value(node, true)?)
            };
            Ok(ChoiceParameter { name, value })
        },
        limits,
    )
}

pub(super) fn picture(node: Node<'_, '_>) -> Read<Option<ItemPicture>> {
    let fields = record(children(node, &[])?, XR, &["Ref", "LoadTransparent"])?;
    if fields.is_empty() {
        return Ok(None);
    }
    let reference = fields
        .get("Ref")
        .copied()
        .map(|node| token(node, &[]))
        .transpose()?;
    let load_transparent = fields
        .get("LoadTransparent")
        .copied()
        .map(|node| flag(&leaf(node, &[])?))
        .transpose()?;
    Ok(Some(ItemPicture {
        reference,
        load_transparent,
    }))
}

pub(super) fn font(node: Node<'_, '_>) -> Read<Option<ItemFont>> {
    let allowed = [
        (None, "ref"),
        (None, "kind"),
        (None, "faceName"),
        (None, "height"),
        (None, "scale"),
        (None, "bold"),
        (None, "italic"),
        (None, "underline"),
        (None, "strikeout"),
    ];
    if children(node, &allowed)?.next().is_some() {
        return Err("unexpected font children");
    }
    if node.attributes().len() == 0 {
        return Ok(None);
    }
    let text = |name| node.attribute(name).map(nonempty).transpose();
    let number = |name| node.attribute(name).map(decimal).transpose();
    let flag = |name| node.attribute(name).map(super::flag).transpose();
    let kind = text("kind")?;
    if kind
        .as_deref()
        .is_some_and(|kind| !matches!(kind, "StyleItem" | "Absolute" | "WindowsFont" | "AutoFont"))
    {
        return Err("unsupported font kind");
    }
    let reference = text("ref")?
        .map(|value| {
            if composite_id(&value) {
                return Ok(value);
            }
            let (namespace, name) = resolve_qname(node, &value)?;
            let prefix = match namespace {
                STYLE => "style",
                SYSTEM_FONT => "sys",
                _ => return Err("unsupported font reference namespace"),
            };
            Ok(format!("{prefix}:{name}"))
        })
        .transpose()?;
    Ok(Some(ItemFont {
        reference,
        kind,
        face_name: node.attribute("faceName").map(str::to_owned),
        height: number("height")?,
        scale: number("scale")?,
        bold: flag("bold")?,
        italic: flag("italic")?,
        underline: flag("underline")?,
        strikeout: flag("strikeout")?,
    }))
}

pub(super) fn period(node: Node<'_, '_>) -> Read<ItemPeriod> {
    let fields = record(
        children(node, &[])?,
        CORE,
        &["variant", "startDate", "endDate"],
    )?;
    let variant = *fields.get("variant").ok_or("missing period variant")?;
    if typed_as(variant)? != (CORE, "StandardPeriodVariant") {
        return Err("invalid period variant type");
    }
    let variant = token(variant, TYPE)?;
    if !STANDARD_PERIOD_VARIANTS.contains(&variant.as_str()) {
        return Err("unsupported period variant");
    }
    let read_date = |key| {
        fields
            .get(key)
            .copied()
            .map(|node| date(&leaf(node, &[])?))
            .transpose()
    };
    Ok(ItemPeriod {
        variant,
        start_date: read_date("startDate")?,
        end_date: read_date("endDate")?,
    })
}

pub(super) fn role_flag(node: Node<'_, '_>) -> Read<ItemRoleFlag> {
    let mut common = None;
    let mut roles = Vec::<ItemRoleOverride>::new();
    for child in children(node, &[])? {
        if child.has_tag_name((XR, "Common")) && common.is_none() {
            common = Some(flag(&leaf(child, &[])?)?);
        } else if child.has_tag_name((XR, "Value")) {
            let name = nonempty(child.attribute("name").ok_or("missing role name")?)?;
            if !name
                .strip_prefix("Role.")
                .is_some_and(unica_metadata::identifier::is_1c_identifier)
                && !unica_xml_format::names::is_valid_uuid(&name)
            {
                return Err("invalid role reference");
            }
            if roles
                .iter()
                .any(|role| role.name.eq_ignore_ascii_case(&name))
            {
                return Err("duplicate role reference");
            }
            roles.push(ItemRoleOverride {
                name,
                value: flag(&leaf(child, NAME)?)?,
            });
        } else {
            return Err("unexpected or duplicate role flag member");
        }
    }
    Ok(ItemRoleFlag {
        common: common.ok_or("missing common visibility")?,
        roles,
    })
}

// Platform StandardPeriodVariant XDTO enumeration.
const STANDARD_PERIOD_VARIANTS: &[&str] = &[
    "Custom",
    "Today",
    "ThisWeek",
    "ThisTenDays",
    "ThisMonth",
    "ThisQuarter",
    "ThisHalfYear",
    "ThisYear",
    "FromBeginningOfThisWeek",
    "FromBeginningOfThisTenDays",
    "FromBeginningOfThisMonth",
    "FromBeginningOfThisQuarter",
    "FromBeginningOfThisHalfYear",
    "FromBeginningOfThisYear",
    "Yesterday",
    "LastWeek",
    "LastTenDays",
    "LastMonth",
    "LastQuarter",
    "LastHalfYear",
    "LastYear",
    "LastWeekTillSameWeekDay",
    "LastTenDaysTillSameDayNumber",
    "LastMonthTillSameDate",
    "LastQuarterTillSameDate",
    "LastHalfYearTillSameDate",
    "LastYearTillSameDate",
    "Tomorrow",
    "NextWeek",
    "NextTenDays",
    "NextMonth",
    "NextQuarter",
    "NextHalfYear",
    "NextYear",
    "NextWeekTillSameWeekDay",
    "NextTenDaysTillSameDayNumber",
    "NextMonthTillSameDate",
    "NextQuarterTillSameDate",
    "NextHalfYearTillSameDate",
    "NextYearTillSameDate",
    "TillEndOfThisWeek",
    "TillEndOfThisTenDays",
    "TillEndOfThisMonth",
    "TillEndOfThisQuarter",
    "TillEndOfThisHalfYear",
    "TillEndOfThisYear",
    "Last7Days",
    "Next7Days",
    "Month",
];
