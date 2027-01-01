use super::{json, serialized_result_size, serialized_value_size, DomainResult, Value};

// resource-limit: view.metadata-overview
// class: format
// unit: bytes
// scope: record
// value: 47104
// resource: Размер обзора объекта вместе с конвертом.
// status: unproven
// origin: #2032
// problem: Клиент может потерять середину большого ответа.
// on-reach: Сначала сворачиваются колонки, затем ветви целиком. Адреса остаются в ответе.
// issue: #2032
// evidence: УТ 11.6.1.61, 259 смоделированных ответов, максимум 45867 байт. Другие клиенты не проверены.
const TARGET: usize = 46 * 1024;

pub(super) fn fit(result: &mut DomainResult) {
    let Some(branches) = result
        .data
        .as_ref()
        .and_then(|v| v.get("branches"))
        .and_then(Value::as_array)
    else {
        return;
    };
    if !branches
        .iter()
        .any(|b| b.get("members").is_some() || b.get("settings").is_some())
        || serialized_result_size(result) <= TARGET
    {
        return;
    }
    let mut cols = Vec::new();
    for (i, b) in branches.iter().enumerate() {
        for (j, m) in b["members"].as_array().into_iter().flatten().enumerate() {
            if let Some(c) = m["columns"].as_array().filter(|a| !a.is_empty()) {
                let Ok(branch) = unica_address::address::QualifiedAddress::parse(
                    b["at"].as_str().unwrap_or_default(),
                ) else {
                    continue;
                };
                let Ok(section) = branch.member(m["name"].as_str().unwrap_or_default()) else {
                    continue;
                };
                let at = format!("{section}.Attribute");
                let reference = json!({"at":at,"count":c.len()});
                let message = json!(format!("Колонки свёрнуты по размеру. Откройте {at}"));
                let savings = serialized_value_size(&m["columns"]).saturating_sub(
                    serialized_value_size(&reference) + serialized_value_size(&message) + 16,
                );
                if savings > 0 {
                    cols.push((savings, i, j, reference, message));
                }
            }
        }
    }
    cols.sort_by_key(|c| std::cmp::Reverse(c.0));
    let mut notes = Vec::new();
    for (_, i, j, reference, message) in cols {
        let Some(data) = result.data.as_mut() else {
            return;
        };
        let m = &mut data["branches"][i]["members"][j];
        if let Some(row) = m.as_object_mut() {
            row.remove("columns");
            row.insert("columnsRef".into(), reference);
        }
        notes.push((i, message.clone()));
        add_note(data, message);
        if serialized_result_size(result) <= TARGET {
            return;
        }
    }
    let Some(data) = result.data.as_ref() else {
        return;
    };
    let mut groups = Vec::new();
    for (i, b) in data["branches"]
        .as_array()
        .into_iter()
        .flatten()
        .enumerate()
    {
        for k in ["members", "settings"] {
            if let Some(rows) = b.get(k) {
                let msg = json!(format!(
                    "Состав свёрнут по размеру. Откройте {}",
                    b["at"].as_str().unwrap_or_default()
                ));
                let saved = serialized_value_size(rows).saturating_sub(serialized_value_size(&msg));
                if saved > 0 {
                    groups.push((saved, i, k, msg));
                }
            }
        }
    }
    groups.sort_by_key(|g| std::cmp::Reverse(g.0));
    for (_, i, key, msg) in groups {
        let Some(data) = result.data.as_mut() else {
            return;
        };
        if let Some(branch) = data["branches"][i].as_object_mut() {
            branch.remove(key);
        }
        if let Some(limits) = data["limits"].as_array_mut() {
            limits.retain(|v| !notes.iter().any(|(index, n)| *index == i && n == v));
        }
        add_note(data, msg);
        if serialized_result_size(result) <= TARGET {
            return;
        }
    }
}

fn add_note(data: &mut Value, message: Value) {
    if let Some(limits) = data["limits"].as_array_mut() {
        limits.push(message)
    } else {
        data["limits"] = json!([message]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn overview_folds_columns_before_whole_branches() {
        let mut result = DomainResult::success("ok");
        result.data = Some(
            json!({"limits":["keep"],"branches":[{"at":"main:Document.Order.TabularSection","count":1,"members":[{"name":"Lines","columns":[{"name":"N","comment":"я".repeat(TARGET)}]}]}]}),
        );
        fit(&mut result);
        assert!(serialized_result_size(&result) <= TARGET);
        let data = result.data.unwrap();
        assert_eq!(data["limits"][0], "keep");
        assert_eq!(
            data["branches"][0]["members"][0]["columnsRef"],
            json!({"at":"main:Document.Order.TabularSection.Lines.Attribute","count":1})
        );
    }
    #[test]
    fn overview_counts_envelope_and_keeps_branch_address() {
        let mut result = DomainResult::success("ok");
        result.data = Some(
            json!({"branches":[{"at":"main:Catalog.C.Attribute","count":1,"members":[{"name":"A","comment":""}]}]}),
        );
        let len = TARGET - serialized_result_size(&result);
        result.data.as_mut().unwrap()["branches"][0]["members"][0]["comment"] =
            json!("x".repeat(len));
        fit(&mut result);
        assert_eq!(serialized_result_size(&result), TARGET);
        result.rev = Some("v".into());
        fit(&mut result);
        let data = result.data.unwrap();
        assert_eq!(
            data["branches"][0],
            json!({"at":"main:Catalog.C.Attribute","count":1})
        );
        assert!(data["limits"][0]
            .as_str()
            .unwrap()
            .contains("main:Catalog.C.Attribute"));
    }
}
