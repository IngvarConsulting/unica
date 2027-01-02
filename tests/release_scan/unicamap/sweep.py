"""Перебор параметров записи: каждое допустимое схемой значение каждого свойства - в XML и обратно."""

from __future__ import annotations

import re
from concurrent.futures import ThreadPoolExecutor
from typing import Any

from .bench import Bench, Pool, delta
from .lab import Lab
from .reads import deep, same
from .server import halted
from .truth import RU, Dump, Node
from .units import params_of

NSTR = "ru = 'Проверка'; en = 'Check'"


def contract(lab: Lab, at: str, op: str, server: Any = None) -> dict[str, Any]:
    c = lab.view(f"{at}.Can.{op}", server)
    return ((c.data.get("props") or {}).get("contract") or {}) if c.ok else {}


def values_of(s: dict[str, Any]) -> list[Any]:
    """Значения, которые схема допускает: все варианты перечня, оба булевых, границы чисел, строка."""
    if "enum" in s:
        return list(s["enum"])
    if "const" in s:
        return [s["const"]]
    t = s.get("type")
    if t == "boolean":
        return [True, False]
    if t in ("integer", "number"):
        lo, hi = s.get("minimum", 0), s.get("maximum", 10)
        return sorted({lo, min(lo + 5, hi), hi if hi < 10 ** 4 else min(lo + 7, hi)})
    if t == "string":
        p = s.get("pattern", "")
        if "=\\\\s*" in p or "\\s*=\\s*'" in p:
            return [NSTR]
        for v in ("Проверка", "Check", "1.0", "http://example.org/x"):
            if re.search(p, v) if p else True:
                return [v]
    return []


def fields(c: dict[str, Any], where: str = "values") -> dict[str, dict[str, Any]]:
    p = (c.get("argsSchema") or {}).get("properties", {}).get(where) or {}
    if where == "items":
        p = p.get("items") or {}
    out = params_of(c.get("argsSchema"), p)
    return {k: v for k, v in out.items() if isinstance(v, dict) and not (k[:1].islower() and k[:1].upper() + k[1:] in out)}


def xml_value(v: Any) -> str:
    return {True: "true", False: "false"}.get(v, str(v)) if isinstance(v, bool) else str(v)


# значения, которые по схеме не подобрать: ссылки на объекты эталона
OWN: dict[tuple[str, str], list[Any]] = {
    ("Configuration", "DefaultStyle"): ["Style.Основной"], ("Configuration", "DefaultLanguage"): ["Language.Русский"], ("Configuration", "ReportsVariantsStorage"): ["SettingsStorage.ХранилищеОтчетов"],
    ("Configuration", "CommonSettingsStorage"): ["SettingsStorage.ХранилищеОтчетов"], ("Configuration", "ReportsUserSettingsStorage"): ["SettingsStorage.ХранилищеОтчетов"],
    ("Configuration", "FormDataSettingsStorage"): ["SettingsStorage.ХранилищеОтчетов"], ("Configuration", "DynamicListsUserSettingsStorage"): ["SettingsStorage.ХранилищеОтчетов"],
    ("Configuration", "DefaultReportAppearanceTemplate"): ["CommonTemplate.Оформление"], ("Configuration", "DefaultInterface"): [], ("Configuration", "URLExternalDataStorage"): [], ("Configuration", "urlExternalDataStorage"): [],
    ("Configuration", "DefaultRoles"): [], ("CommonCommand", "Group"): ["FormNavigationPanelGoTo"], ("FunctionalOption", "Location"): ["Constant.ОсновнойСклад"], ("EventSubscription", "Event"): ["OnWrite", "BeforeWrite"], ("Language", "LanguageCode"): [],
    ("EventSubscription", "Handler"): ["CommonModule.ОбщегоНазначения.ПриЗаписиСправочника"]}


def props(lab: Lab, d: Dump, pool: Pool) -> None:
    """props.set по одному объекту каждого вида."""
    jobs = []
    for o in [d.conf, *dict((x.kind, x) for x in reversed(d.objects)).values()]:
        unit = f"props.set {o.kind}"
        c = contract(lab, o.address, "props.set")
        lab.schema[unit] = {"group": "props", "fields": fields(c), "at": o.address}
        for f, s in fields(c).items():
            jobs.append((o, unit, f, s, OWN.get((o.kind, f), values_of(s))))

    def one(j: tuple) -> None:
        o, unit, f, s, vals = j
        with pool.take() as b:
            prop(lab, b, o, unit, f, vals)

    with ThreadPoolExecutor(len(pool.all)) as ex:
        for _ in ex.map(lambda j: lab.safe(f"{j[1]}.{j[2]}", one, j), jobs):
            pass


def prop(lab: Lab, b: Bench, o: Node, unit: str, f: str, vals: list[Any]) -> None:
    cid, ru = f"{unit.replace(' ', '.')}.{f}", RU.get(o.kind, o.kind)
    path = f"src/{o.file}"
    if not vals:
        lab.add(cid, f"{ru}: свойство {f}", None, tool=unit, param=f, area="param", expected="значение, которое сканер умеет подобрать", actual="схема не подсказывает значение", cause="no-value")
        return
    refused, wrong, unseen, stray, done = [], [], [], [], 0
    last, cut, dark = None, False, False    # сорвался вызов записи; сорвалось чтение записанного
    for v in vals:
        b.back()
        c, token = b.plan(lab, o.address, {"op": "props.set", "args": {"values": {f: v}}})
        last = c
        if halted(c.r):
            cut = True
            continue
        if not c.ok:
            if c.code not in ("no_change", "already_satisfied"):
                refused.append(f"{v!r}: {c.r.get('summary')}")
            continue
        before = b.read(path)
        if token:
            x = b.run(lab, token)
            if halted(x.r):
                cut = True
                continue
            if not x.ok:
                refused.append(f"{v!r}: план принят, исполнение отказано: {x.r.get('summary')}")
                continue
        after = b.read(path)
        done += 1
        ch = delta(before, after)
        names = {k.split("/ChildObjects/")[1].split("/")[0] if "/ChildObjects/" in k else k.split("/Properties/")[1].split("/")[0].split("#")[0] for k in ch if "/Properties/" in k or "/ChildObjects/" in k}
        if str(v) and isinstance(v, str) and v == NSTR:
            got = "Проверка" in after.decode("utf-8", "replace") and "Check" in after.decode("utf-8", "replace")
        else:
            tag = {"Periodicity": "InformationRegisterPeriodicity"}.get(f, f) if o.kind == "InformationRegister" else f
            m = re.search(rf"<{tag}>([^<]*)</{tag}>", after.decode("utf-8-sig", "replace")[:60000])
            got = m is not None and m[1] == xml_value(v)
        if not got:
            wrong.append(f"{v!r}: в XML {sorted(ch.items())[:3]}")
        if extra := set() if f == "Name" else names - {f, "InformationRegisterPeriodicity" if f == "Periodicity" else f}:
            stray.append(f"{v!r}: заодно изменены {sorted(extra)}")
        others = [p for p in b.was if p != path and b.read(p) != b.was[p]]
        if others:
            stray.append(f"{v!r}: изменены другие файлы {others[:3]}")
        r = lab.view(o.address, b.server)
        dark = dark or halted(r.r)
        seen = deep(r.data.get("props"))
        if f.lower() in seen and not same(v, seen[f.lower()]) and got:
            unseen.append(f"{v!r}: view показывает {seen[f.lower()]!r}")
    lab.add(cid, f"{ru}: {f} - каждое значение из схемы принято и записано", not refused and not wrong, tool=unit, param=f, area="write", cause="value-refused" if refused else "value-not-written", call=last, expected="значение в XML", actual="\n".join(refused + wrong)[:1500], cut=cut)
    if done or cut or refused:    # ни одно значение не записано: проверять нечего, но и пропасть проверка не должна
        lab.add(f"{cid}.only", f"{ru}: {f} - изменено только это свойство", not stray if done else None, tool=unit, param=f, area="write", cause="stray-change" if done else "no-answer" if cut else "refused", call=last, expected="одно свойство", actual="\n".join(stray), cut=cut)
        lab.add(f"{cid}.seen", f"{ru}: {f} - view показывает записанное", not unseen if done else None, tool=unit, param=f, area="answer", cause="write-not-seen" if done else "no-answer" if cut else "refused", call=last, expected="новое значение", actual="\n".join(unseen), cut=cut or dark)


# ─────────────── составные операции: каждый параметр должен что-то менять ───────────────

TYPES = [{"variants": [v]} for v in ({"kind": "string", "length": 20, "allowedLength": "fixed"}, {"kind": "number", "digits": 10, "fraction": 2, "sign": "nonNegative"}, {"kind": "boolean"}, {"kind": "date", "fractions": "date"},
                                     {"kind": "reference", "metadataPath": "Catalog.Склады"}, {"kind": "reference", "metadataPath": "Enum.ВидыЦен"}, {"kind": "definedType", "metadataPath": "DefinedType.Владелец"})]
STR = {"variants": [{"kind": "string", "length": 50, "allowedLength": "variable"}]}
NUM = {"variants": [{"kind": "number", "digits": 15, "fraction": 2, "sign": "any"}]}
CAT, FORM, REP = "Catalog.Контрагенты", "Document.ЗаказПокупателя.Form.ФормаДокумента", "Report.АнализПродаж.Template.ОсновнаяСхема"
UUID = "a1b2c3d4-1111-4111-8111-111111111111"
MEMBERS: list[tuple[str, str, str, dict[str, Any], dict[str, list[Any]]]] = [   # операция, адрес, items|values, основа, значения для особых полей
    ("attribute.add", CAT, "items", {"name": "Новый", "type": STR}, {"type": TYPES, "position": [{"before": "ИНН"}, {"after": "ИНН"}], "fillValue": [{"kind": "string", "value": "а"}]}),
    ("attribute.set", f"{CAT}.Attribute.ИНН", "values", {}, {"type": TYPES[:1], "newName": ["Иной"], "position": [{"after": "ОсновнойДоговор"}], "fillValue": [{"kind": "string", "value": "а"}]}),
    ("tabularSection.add", CAT, "items", {"name": "Новая"}, {"position": [{"before": "КонтактнаяИнформация"}], "attributes": [[{"name": "А", "type": STR}]]}),
    ("tabularSection.set", f"{CAT}.TabularSection.КонтактнаяИнформация", "values", {}, {"newName": ["Контакты"], "position": []}),
    ("dimension.add", "InformationRegister.ЦеныНоменклатуры", "items", {"name": "Новое", "type": STR}, {"type": TYPES, "position": [{"before": "ВидЦены"}], "fillValue": [{"kind": "string", "value": "а"}]}),
    ("dimension.set", "InformationRegister.ЦеныНоменклатуры.Dimension.ВидЦены", "values", {}, {"type": [], "newName": ["Вид"], "position": [{"before": "Номенклатура"}], "fillValue": []}),
    ("resource.add", "InformationRegister.ЦеныНоменклатуры", "items", {"name": "Новый", "type": NUM}, {"type": TYPES, "position": [{"before": "Цена"}], "fillValue": [{"kind": "number", "value": "5"}]}),
    ("resource.set", "InformationRegister.ЦеныНоменклатуры.Resource.Цена", "values", {}, {"type": [], "newName": ["Стоимость"], "position": [], "fillValue": [{"kind": "number", "value": "5"}]}),
    ("enumValue.add", "Enum.ВидыЦен", "items", {"name": "Новое"}, {"position": [{"before": "Розничная"}, {"after": "Оптовая"}][:1]}),
    ("enumValue.set", "Enum.ВидыЦен.EnumValue.Оптовая", "values", {}, {"newName": ["Опт"], "position": [{"after": "Розничная"}], "color": []}),
    ("column.add", "DocumentJournal.ЖурналПродаж", "items", {"name": "Новая"}, {"type": [], "position": [{"before": "Сумма"}]}),
    ("command.add", CAT, "items", {"name": "Новая"}, {"position": [{"before": "ОткрытьДосье"}]}),
    ("command.set", f"{CAT}.Command.ОткрытьДосье", "values", {}, {"newName": ["Досье"], "position": []}),
    ("predefinedItem.add", CAT, "items", {"id": UUID, "name": "Новый"}, {"id": [], "code": ["000000077"], "description": ["Описание"], "isFolder": [True]}),
    ("predefinedItem.set", f"{CAT}.PredefinedItem.Служебный", "values", {}, {"newName": ["Иной"], "code": ["000000077"], "description": ["Описание"], "isFolder": []}),
    ("template.add", CAT, "items", {"name": "Новый"}, {"templateType": ["SpreadsheetDocument", "DataCompositionSchema"], "synonym": [NSTR]}),
    ("form.add", CAT, "items", {"name": "Новая"}, {"type": ["ObjectForm", "ListForm", "ChoiceForm"]}),
    ("parameter.add", REP, "items", {"name": "Новый", "type": "string"}, {"type": ["string", "date", "boolean"], "title": [NSTR], "value": [], "values": [], "availableValues": [], "valueType": [], "expression": ["1 + 1"], "use": ["Always", "Auto"]}),
    ("parameter.set", f"{REP}.Parameter.Период", "values", {}, {"type": [], "title": [NSTR], "value": [], "values": [], "availableValues": [], "valueType": [], "expression": ["1 + 1"], "use": ["Always"]}),
    ("field.set", f"{REP}.DataSet.Продажи.Field.Номенклатура", "values", {}, {"type": [], "title": [NSTR], "useRestriction": [{"field": True}, {"condition": True}, {"group": True}, {"order": True}], "attributeUseRestriction": [{"field": True}], "presentationExpression": ["1 + 1"], "field": ["Ссылка"]}),
    ("fieldRole.set", f"{REP}.DataSet.Продажи.Field.Номенклатура", "values", {}, {"role": [{"dimension": True}, {"account": True}, {"ignoreNullValues": True}, {"required": True}, {"parentDimension": "Группа"}]}),
    ("table.add", "ExternalDataSource.СтараяБаза", "items", {"name": "Новая", "tableType": "Table", "nameInDataSource": "n"}, {"tableType": [], "expressionInDataSource": [], "nameInDataSource": ["other"]}),
]
ITEMS = {"InputField": {"path": "Объект.Склад"}, "CheckBoxField": {"path": "Объект.Срочный"}, "LabelField": {"path": "Объект.Склад"}, "Button": {"command": "Заполнить"}, "UsualGroup": {}, "Pages": {}, "Table": {"path": "Подбор"}, "CommandBar": {}, "LabelDecoration": {"title": NSTR}}


def members(lab: Lab, pool: Pool) -> None:
    jobs = []
    for op, at, where, base, own in MEMBERS:
        for f, s in fields(contract(lab, f"main:{at}", op), where).items():
            if f != "name":
                jobs.append((op, at, where, base, f, own.get(f, values_of(s)), op))
    schema = (contract(lab, f"main:{FORM}", "item.add").get("argsSchema") or {}).get("properties", {}).get("items", {}).get("items", {})
    for v in schema.get("anyOf") or []:
        names = (v["properties"].get("type") or {}).get("enum") or []
        t = next((n for n in names if n in ITEMS), None)
        if t is None:
            continue
        lab.schema[f"item.add {t}"] = {"group": "form", "fields": {k: x for k, x in v["properties"].items() if k not in ("name", "type")}, "at": f"main:{FORM}", "about": "Элемент формы"}
        for f, s in v["properties"].items():
            if f not in ("name", "type", "after", "_dynList", "commandName", "stdCommand", "picture", "backColor", "font", "footerDataPath", "titleDataPath", "rowPictureDataPath", "commandSource") and not f.startswith("multipleValue"):
                if "only with `_dynList" in str(s) or t == "Table" and f in ("autoRefresh", "autoRefreshPeriod", "choiceFoldersAndItems", "restoreCurrentRow", "showRoot", "allowRootChoice", "updateOnDataChange", "allowGettingCurrentRowURL"):
                    continue    # только для динамического списка
                jobs.append(("item.add", FORM, "items", {"name": "НовыйЭлемент", "type": t, **ITEMS[t]}, f, [] if f in ITEMS[t] and f != "title" else values_of(s), f"item.add {t}"))

    def one(j: tuple) -> None:
        op, at, where, base, f, vals, unit = j
        cid, title = f"member.{unit.replace(' ', '.')}.{f}", f"{unit}: параметр {f}"
        if not vals:
            lab.add(cid, title, None, tool=unit, param=f, area="param", expected="значение, которое сканер умеет подобрать", actual="проверки нет", cause="no-value")
            return
        with pool.take() as b:
            def act(args: dict[str, Any]) -> tuple[Any, str]:
                b.back()
                if not args:
                    return None, ""
                c, token = b.plan(lab, f"main:{at}", {"op": op, "args": {where: [args] if where == "items" else args}})
                if not c.ok:
                    return c, "отказ: " + str(c.r.get("summary"))
                x = b.run(lab, token) if token else c
                if not x.ok:
                    return x, "отказ: план принят, исполнение отказано: " + str(x.r.get("summary"))
                from .writes import current
                return x, "\n".join(p + "\n" + re.sub(r"[0-9a-f]{8}-[0-9a-f-]{27}", "", (d or b"").decode("utf-8", "replace")) for p, d in sorted(current(b).items()))
            last, zero = act(base)
            out, refused, cut = {}, [], bool(last) and halted(last.r)
            for v in vals:
                last, got = act({**base, f: v})
                if halted(last.r):
                    cut = True
                elif got.startswith("отказ: "):
                    refused.append(f"{v!r}: {got[7:]}")
                else:
                    out[str(v)] = got
            lab.add(cid, f"{title} - допустимые значения приняты", not refused, tool=unit, param=f, area="param", cause="value-refused", call=last, expected="каждое значение из схемы принято", actual="\n".join(refused[:8]), cut=cut)
            if out or cut or refused:
                silent = [v for v, g in out.items() if g == zero and len(out) == 1] or ([] if len(set(out.values())) == len(out) else [f"{len(out)} значений дают {len(set(out.values()))} разных записей"])
                lab.add(f"{cid}.effect", f"{title} - меняет записанное", not silent if out and not cut else None, tool=unit, param=f, area="param", cause="no-answer" if cut else "param-no-effect" if out else "refused", call=last, expected="разные значения - разная запись", actual=str(silent))
    with ThreadPoolExecutor(len(pool.all)) as ex:
        list(ex.map(lambda j: lab.safe(f"member.{j[6]}.{j[4]}", one, j), jobs))
