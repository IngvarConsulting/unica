"""Чтение: узлы, свойства, состав, типы, модули, методы, тексты - против независимого разбора выгрузки."""

from __future__ import annotations

import json
import re
import xml.etree.ElementTree as ET
from collections import Counter
from collections.abc import Iterable, Iterator
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
from typing import Any

from .lab import Call, Lab, plain
from .bsltext import regions
from .truth import MD, RU, V8, Dump, Node, handlers, limits, methods, nstr, tag, types

WORKERS = 6
# где у unica свойство названо иначе, чем в выгрузке
ALIAS = {"informationregisterperiodicity": "periodicity", "namespace": "targetnamespace", "methodname": "implementationat", "configurationextensioncompatibilitymode": "extensioncompatibilitymode",
         "synchronousplatformextensionandaddincallusemode": "synchronouscallusemode", "mainclientapplicationwindowmode": "mainwindowmode", "mainclientapplicationwindowinterfacevariant": "mainwindowinterfacevariant", "clientapplicationwindowsopenvariant": "windowsopenvariant"}
SECTIONS = {"Attribute": "Attribute", "TabularSection": "TabularSection", "Dimension": "Dimension", "Resource": "Resource", "EnumValue": "EnumValue", "Command": "Command", "Form": "Form", "Template": "Template",
            "AccountingFlag": "AccountingFlag", "ExtDimensionAccountingFlag": "ExtDimensionAccountingFlag", "AddressingAttribute": "AddressingAttribute", "Column": "Column", "URLTemplate": "URLTemplate", "Operation": "Operation",
            "Recalculation": "Recalculation", "Table": "Table", "Cube": "Cube", "Function": "Function", "Subsystem": "Subsystem", "IntegrationServiceChannel": "Channel"}
# уточнения типа: как их называет выгрузка и как unica
LIMITS = {"Length": "length", "AllowedLength": "allowedLength", "Digits": "digits", "FractionDigits": "fraction", "AllowedSign": "sign", "DateFractions": "fractions"}
KIND = {"xs:string": "string", "xs:decimal": "number", "xs:boolean": "boolean", "xs:dateTime": "date", "v8:UUID": "uuid", "v8:ValueStorage": "valueStorage"}
HOW = {"&перед": "before", "&before": "before", "&после": "after", "&after": "after", "&вместо": "instead", "&around": "instead", "&изменениеиконтроль": "changeAndValidate", "&changeandvalidate": "changeAndValidate"}


# разделы карточки, внутри которых лежат свойства самого объекта. Любой другой раздел - сведение о чём-то ещё: автор, история
INNER = ("properties", "forms", "declaration", "commonModule")


def deep(v: Any) -> dict[str, Any]:
    """Все свойства объекта одним уровнем, без учёта регистра первой буквы."""
    out: dict[str, Any] = {}
    if isinstance(v, dict):
        for k, x in v.items():
            if k in INNER:
                out |= deep(x)
            out.setdefault(k.lower(), x)
    return out


def spread(v: Any) -> Iterator[tuple[str, Any]]:
    """Те же свойства, но каждое столько раз, сколько оно показано."""
    if isinstance(v, dict):
        for k, x in v.items():
            if k in INNER:
                yield from spread(x)
            yield k.lower(), x


def same(want: Any, got: Any) -> bool:
    if want in ("", None) and got in ("", None, "none", []):
        return True
    if isinstance(got, (int, float)) and not isinstance(got, bool):
        got = str(got)
    if isinstance(got, bool) or isinstance(want, bool):
        return str(want).lower() == str(got).lower()
    a, b = str(want), str(got)
    return a == b or a.lower() == b.lower() or b.endswith(":" + a) or b.split(":", 1)[-1].replace(".Method.", ".") == a.removeprefix("CommonModule.") or b.split(":", 1)[-1].replace(".Method.", ".") == a


def variants(t: list[str]) -> list[str]:
    """Состав типа словами unica: вид и путь метаданных."""
    out = []
    for x in t:
        if x in KIND:
            out.append(KIND[x])
        elif m := re.match(r"cfg:(Characteristic|DefinedType)\.(.+)$", x):
            out.append({"Characteristic": "characteristicTypes ChartOfCharacteristicTypes.", "DefinedType": "definedType DefinedType."}[m[1]] + m[2])
        elif m := re.match(r"cfg:(\w+?)(Ref|Object)\.(.+)$", x):
            out.append(f"{'object' if m[2] == 'Object' else 'reference'} {m[1]}.{m[3]}")
        else:    # все справочники или все документы сразу
            out.append("referenceFamily " + x.split(":", 1)[-1])
    return sorted(out)


def shown(t: Any) -> list[str] | None:
    if not isinstance(t, dict) or "variants" not in t:
        return None
    return sorted(" ".join(str(x) for x in (v.get("kind"), v.get("metadataPath") or v.get("typeName")) if x) for v in t["variants"])


def rated(e: Any, t: Any) -> tuple[list[tuple[str, str]], list[tuple[str, str]]]:
    """Длина, точность, знак и части даты: в выгрузке и в ответе."""
    return sorted((LIMITS[k], v) for k, v in limits(e) if k in LIMITS), sorted((k, str(v[k]).lower()) for v in t["variants"] for k in LIMITS.values() if k in v)


def filled(n: Node, got: dict[str, Any]) -> list[str]:
    """Обязательность, значение заполнения и шаблон адреса: что в ответе не так, как в выгрузке."""
    text = lambda x: n.prop(x).text or "" if n.prop(x) is not None else ""  # noqa: E731
    real, f = {"required": text("FillChecking") == "ShowError", "template": text("Template")}, got.get("fillvalue") or {}
    out = [f"{k}: в выгрузке {v!r}, в ответе {got[k]!r}" for k, v in real.items() if k in got and got[k] != v]
    show = f["value"] if "value" in f else f"{f.get('metadataPath')}.{f['item']}" if "item" in f else None    # ссылка показана путём и именем внутри него
    return out + ([] if show is None or str(show).lower() == text("FillValue").lower() else [f"fillValue: в выгрузке {text('FillValue')!r}, в ответе {show!r}"])


def words(v: Any) -> Iterator[str]:
    """Все строки разобранного комментария. В других полях могут быть слова самой unica: например, почему он не разобран."""
    known = ("text", "description", "parameters", "returns", "example", "callOptions", "seeAlso", "otherSections", "name", "types", "typeText", "keys", "title")
    for x in v if isinstance(v, list) else [x for k, x in v.items() if k in known] if isinstance(v, dict) else ():
        yield from words(x)
    if isinstance(v, str):
        yield v


def off(want: Iterable[Any], got: Iterable[Any]) -> str:
    """Чем ответ отличается от правды, построчно: чего нет, что лишнее, что повторено. Порядок строк не важен.

    Поля, которых эталон не знает, пропускаются: новое сведение в верном ответе - не ошибка."""
    want = list(want)
    keys = {k for x in want if isinstance(x, dict) for k in x}
    row = lambda x: x if isinstance(x, str) else json.dumps({k: v for k, v in x.items() if k in keys} if keys and isinstance(x, dict) else x, ensure_ascii=False, sort_keys=True)  # noqa: E731
    w, g = Counter(map(row, want)), Counter(map(row, got))
    lost, more = sorted((w - g).elements()), sorted((g - w).elements())
    return "\n".join([*(f"нет: {x}" for x in lost[:6]), *(f"лишнее: {x}" for x in more[:6])]) + (f"\nвсего нет {len(lost)}, лишних {len(more)}" if len(lost) > 6 or len(more) > 6 else "")


def agree(a: Any, b: Any) -> bool:
    """Две записи об одном не противоречат друг другу. Поле, которое есть только в одной из них, - не ошибка."""
    if isinstance(a, dict) and isinstance(b, dict):
        return all(agree(a[k], b[k]) for k in a.keys() & b.keys())
    if isinstance(a, list) and isinstance(b, list):
        return len(a) == len(b) and all(map(agree, a, b))
    return a == b


def free(d: Dump) -> dict[str, Any]:
    """Пометка о поддержке: файла поставщика в эталоне нет, поэтому менять можно всё."""
    return {"editable": True, "reason": "notSupported" if d.name == "main" else "extension", "policy": "deny"}


def twigs(at: str, a: list[dict[str, Any]], b: list[dict[str, Any]]) -> bool:
    """Ветви узла at в строке списка и в карточке сходятся: общие не противоречат, известные эталону есть в обеих.
    Новая ветвь может быть только в одной из них."""
    left, right = ({str(x.get("at")): x for x in y} for y in (a, b))
    known = {*SECTIONS.values(), "Module"}
    return len(left) + len(right) == len(a) + len(b) and all(
        re.fullmatch(re.escape(at) + r"\.\w+", k) and (agree(plain("items", left[k]), right[k]) if k in left and k in right else k.split(".")[-1] not in known) for k in left | right)


# сколько модулей платформа допускает у объекта: ветвь Module считает возможные, а не записанные
SLOTS = {**dict.fromkeys("CommonForm CommonCommand Command Enum DocumentJournal FilterCriterion SettingsStorage Sequence WebService HTTPService IntegrationService Bot".split(), 1),
         **dict.fromkeys("Constant Catalog Document ExchangePlan Report DataProcessor InformationRegister AccumulationRegister AccountingRegister CalculationRegister ChartOfCharacteristicTypes ChartOfAccounts ChartOfCalculationTypes BusinessProcess Task".split(), 2)}
AREAS = {"ПрограммныйИнтерфейс": "public"}    # области эталона, которые что-то говорят о назначении метода
# ветви, которых unica 0.18.0 в карточке не называет, хотя узлы есть: потерю самих узлов ловят проверки part.*
UNLISTED = {("IntegrationService", "Channel"), ("Sequence", "Dimension"), ("Sequence", "Relation"), ("Bot", "Relation"), ("Role", "Relation")}


def titled(n: Node, title: Any) -> bool:
    """Заголовок узла - его имя или синоним. Регистр не важен: у общей формы свой заголовок."""
    return str(title).lower() in {x.lower() for x in (n.name, f"Common module {n.name}", *(s.text or n.name for s in n.e.iterfind(f"{MD}Properties/{MD}Synonym//{V8}content")))}


LINKS = (None, "inputByString", "registerRecord", "basedOn", "owner", "registeredDocument", "content", "subsystem")


def unlike(d: Dump, o: Node, rows: list[dict[str, Any]]) -> str:
    """Чем строки ветви Relation расходятся с выгрузкой. Связь, о которой эталон не знает, - новое сведение."""
    return off(related(d, o), [x for x in rows if x.get("relation") in LINKS])


def related(d: Dump, o: Node) -> list[dict[str, Any]]:
    """Связи объекта по его описателю, составу плана обмена и составу подсистем."""
    out: list[dict[str, Any]] = []

    def add(how: str, path: str, **more: Any) -> None:
        out.append({"relation": how, "at": f"{d.name}:{path}", "kind": path.split(".")[-2], **more})
    for name, how in (("InputByString", "inputByString"), ("RegisterRecords", "registerRecord"), ("BasedOn", "basedOn"), ("Owners", "owner"), ("RegisteredDocuments", "registeredDocument"), ("Content", "content")):
        for x in o.prop(name) if o.prop(name) is not None else ():
            add(how, (x.text or "").strip())
    f = d.root / o.file.removesuffix(".xml") / "Ext/Content.xml"
    for x in ET.parse(f).getroot() if o.kind == "ExchangePlan" and f.exists() else ():
        add("content", x[0].text or "", autoRecord=x[1].text)
    inside = {}
    for f in sorted((d.root / "Subsystems").rglob("*.xml"), key=Path.as_posix):
        p = f.relative_to(d.root).with_suffix("").parts
        if "Ext" not in p:
            inside[".".join(f"Subsystem.{x}" for x in p[1::2])] = [(x.text or "").strip() for x in ET.parse(f).getroot().iterfind(f"*/{MD}Properties/{MD}Content/*")]
    me = o.address.split(":")[1]
    for s, has in inside.items():
        if any(me in more for x, more in inside.items() if x == s or x.startswith(s + ".")):
            add("subsystem", s, direct=me in has)
    return out


def content(d: Dump, o: Node) -> tuple[dict[str, Any], dict[str, int]]:
    """Свойства и ветви карточки, которые unica считает по содержимому: права роли, пакет XDTO, форма, задание, макет."""
    ext = d.root / o.file.removesuffix(".xml") / "Ext"
    if o.kind == "ScheduledJob":
        m, _, f = (o.props.findtext(f"{MD}MethodName") or "").rpartition(".")
        return {"handlerModule": m, "handlerMethod": f}, {}
    if o.kind == "CommonTemplate":
        return {"format": o.props.findtext(f"{MD}TemplateType")}, {}
    if o.kind == "Role" and (ext / "Rights.xml").exists():
        root = ET.parse(ext / "Rights.xml").getroot()
        rights = [x.findtext("{*}value") for x in root.iterfind("{*}object/{*}right")]
        return {"totalallowed": rights.count("true"), "totaldenied": rights.count("false")}, {"Right": len(root.findall("{*}object"))}
    if o.kind == "XDTOPackage" and (ext / "Package.bin").exists():
        n = Counter(tag(x) for x in ET.parse(ext / "Package.bin").getroot())
        kinds = n["valueType"] + n["objectType"]
        return {"valueTypes": n["valueType"], "objectTypes": n["objectType"], "globalProperties": n["property"], "total": kinds + n["property"]}, {"Namespace": 1, "Type": kinds, "Property": n["property"]}
    if o.kind == "CommonForm" and (ext / "Form.xml").exists():
        root = ET.parse(ext / "Form.xml").getroot()
        return {"title": nstr(root.find("{*}Title")), "commandBarLocation": root.findtext("{*}CommandBarLocation") or "Auto", "isExtension": root.find("{*}BaseForm") is not None, "AutoTitle": root.findtext("{*}AutoTitle") != "false"}, {}
    return {}, {}


def branches(n: Node, at: str, c: Call, more: dict[str, int], known: Iterable[str] = (), below: int | None = None) -> list[str]:
    """Чем ветви карточки расходятся с выгрузкой. known - число узлов в них сверяет отдельная проверка.
    below - сколько ещё связей может быть: у подсистемы вместе со вложенными, у других с теми, о которых эталон не знает."""
    rows = c.data.get("branches") or []
    want = {**dict.fromkeys(SECTIONS.values() if n.kind != "CommonForm" else (), 0), **Counter(SECTIONS.get(x.kind, x.kind) for x in n.children()), "Module": SLOTS.get(n.kind, 0), **more}
    if n.kind == "Document" and n.prop("ObjectBelonging") is None:    # свойства стандартных реквизитов в выгрузке не заданы, а сами реквизиты есть у любого своего документа
        want["StandardAttribute"] = 5
    seen = Counter(str(b.get("at")).removeprefix(at + ".") for b in rows)
    out = [f"{at}: чужая ветвь {b}" for b in rows if not re.fullmatch(re.escape(at) + r"\.\w+", str(b.get("at"))) or type(b.get("count", 0)) not in (int, type(None))]
    out += [f"{at}: ветвь {k} повторена" for k, x in seen.items() if x > 1]
    out += [f"{at}: нет ветви {k}, а узлов {x}" for k, x in want.items() if x and not seen[k] and (n.kind, k) not in UNLISTED]
    out += [f"{at}: в ветви {k} узлов {want[k]}, показано {b['count']}" for b in rows if (k := str(b.get("at")).split(".")[-1]) in want and k not in known and b.get("count") not in (None, want[k], below if k == "Relation" else None)]
    ops = Counter(str(x.get("op")) for x in c.data.get("can") or [])
    return out + [f"{at}: операция {k} показана {x} раз" for k, x in ops.items() if x > 1 or not re.fullmatch(r"\w+(\.\w+)+", k)] + ([] if titled(n, c.data.get("title")) else [f"{at}: заголовок {c.data.get('title')!r}"])


def objects(lab: Lab, d: Dump) -> None:
    """Карточка каждого объекта и списки по видам."""
    pre = "" if d.name == "main" else f"{d.name}."
    stray: list[str] = []
    mods = list(d.modules())
    planned = {(x[0].text, o.address) for o in d.of("ExchangePlan") for x in ET.parse(d.root / o.file.removesuffix(".xml") / "Ext/Content.xml").getroot()}

    def kind(k: str) -> None:
        want = [f"{d.name}:{k}.{n}" for x, n in d.order if x == k]    # адрес целиком: чужой вид или чужой набор с тем же именем - ошибка
        c, items = lab.pages("view", {"at": f"{d.name}:{k}"})
        got = [i.get("at") for i in items]
        for i in items:
            if o := d.by.get(i.get("at")):
                p = i.get("props") or {}
                real = {"kind": k, "title": o.name, "synonym": nstr(o.prop("Synonym")), "children": len(o.children()), "inExchangePlan": any(x == f"{k}.{o.name}" for x, _ in planned)}
                stray.extend(f"{o.address} в списке: {x} - {i.get(x, p.get(x))!r}, в выгрузке {v!r}" for x, v in real.items() if (x in i or x in p or x in ("kind", "title")) and i.get(x, p.get(x)) != v)
        lab.add(f"{pre}list.{k}", f"{RU[k]}: список полный и в порядке конфигурации", c.ok and got == want, tool="view", param="at", cause="list-wrong", table="Описатели объектов", call=c, expected=want, actual=got if c.ok else "")

    def one(o: Node) -> None:
        c = lab.view(o.address)
        tid = f"{pre}node.{o.kind}.{o.name}"
        if not lab.add(tid, f"{o.kind}.{o.name}: карточка прочитана", c.ok, tool="view", param="at", sev="crit", cause="node-refused", table="Описатели объектов", call=c, expected="ok: true"):
            return
        got, wrong, absent = deep(c.data.get("props")), [], []
        got.setdefault("synonym", None)
        for name, want in o.scalars().items():
            if name in ("Name", "ObjectBelonging", "ExtendedConfigurationObject"):
                continue
            key = name.lower() if name.lower() in got else ALIAS.get(name.lower(), name.lower())
            if key not in got or want in ("", None) and got[key] is None:
                absent += [name] if want not in ("", None) else []
            elif odd := [x for x in [got[key], *(x for k, x in spread(c.data.get("props")) if k == key)] if x is None and want not in ("", None) or not same(want, x)]:
                wrong.append(f"{name}: в выгрузке {want!r}, в ответе {odd[0]!r}")
        for name in ("Type", "CommandParameterType"):    # константа, определяемый тип, параметр сеанса, общая команда
            e = o.prop(name)
            if e is not None and (seen := shown(got.get(name.lower()))) is not None:
                ends = rated(e, got[name.lower()])
                wrong += [f"{name}: в выгрузке {a}, в ответе {b}" for a, b in ((variants(types(e)), seen), ends) if a != b]
        if d.name != "main":    # объект расширения: чей он и что расширяет
            own = o.props.findtext(f"{MD}ExtendedConfigurationObject")
            real = {"belonging": "borrowed", "parentid": own, "parentstatus": "resolved", "extends": f"main:{o.kind}.{o.name}", "overridescount": len([x for x in str(got.get("overrides") or "").split(", ") if x])} if own else {"belonging": "own", "extends": None, "parentid": None}
            wrong += [f"{k}: в выгрузке {v!r}, в ответе {got.get(k)!r}" for k, v in real.items() if got.get(k) != v]
        real, inner = content(d, o)
        wrong += [f"{k}: в выгрузке {v!r}, в ответе {got[k.lower()]!r}" for k, v in real.items() if k.lower() in got and got[k.lower()] != v]
        wrong += [f"{k}: {v!r}" for k, v in (c.data.get("props") or {}).items() if k in ("kind", "ownerKind") and v != o.kind]
        wrong += [] if agree(free(d), got.get("support") or {}) else [f"support: {got['support']}"]
        absent = [a for a in absent if not any(a.lower() in str(x).lower() for x in c.data.get("limits") or [])]
        lab.add(f"{tid}.props", f"{o.kind}.{o.name}: свойства совпадают с выгрузкой", not wrong, tool="view", param="at", cause="props-wrong", table="Описатели объектов", call=c, expected="значения из XML", actual="\n".join(wrong))
        lab.add(f"{tid}.shown", f"{o.kind}.{o.name}: заданные свойства показаны или названы в limits", not absent, tool="view", param="at", area="answer", sev="minor", cause="props-absent", table="Описатели объектов", call=c,
                expected="каждое непустое свойство описателя", actual="нет в ответе: " + ", ".join(absent) if absent else "")
        counts = {b.get("at"): b.get("count") for b in c.data.get("branches") or []}
        kids: dict[str, list[Node]] = {}
        for ch in o.children():
            kids.setdefault(ch.kind, []).append(ch)
        for k, nodes in kids.items():
            branch(lab, pre, o, k, nodes, counts, stray)
        own = [t for at, _, t in mods if at == o.address]    # общий модуль сам себе модуль. Interface - его методы в трёх разрезах, событий и своих переменных в эталоне нет
        more = {"Method": len(methods(own[0])), "Region": len(regions(own[0])), "Body": len(own[0].rstrip("\n").split("\n")), "Interface": 3, "Event": 0, "Variable": 0} if own else inner
        stray.extend(f"{b['at']}: {b['bytes']} байт" for b in c.data.get("branches") or [] if own and b.get("bytes", 0) and b["bytes"] != (d.root / o.file.removesuffix(".xml") / "Ext/Module.bsl").stat().st_size - 3)
        f = d.root / o.file.removesuffix(".xml") / "Ext/Predefined.xml"
        more["PredefinedItem"] = sum(tag(x) == "Item" for x in ET.parse(f).getroot().iter()) if f.exists() else 0
        if o.kind == "EventSubscription":
            more["Relation"] = len(types(o.prop("Source"))) + 1
        elif o.kind not in ("CommonAttribute", "FunctionalOption", "FilterCriterion"):    # у них состав показан свойством
            more["Relation"] = len(related(d, o))
        tree = [d.root / o.file, *(d.root / o.file).with_suffix("").rglob("*.xml")] if o.kind == "Subsystem" else []
        below = {(x.text or "").strip() for p in tree if "Ext" not in p.parts for x in ET.parse(p).getroot().iterfind(f"*/{MD}Properties/{MD}Content/*")}
        n = counts.get(f"{o.address}.Relation")
        if type(n) is int and n > more.get("Relation", n) and n != len(below):    # связей больше, чем знает эталон: столько же должно быть и строк
            _, rows = lab.pages("view", {"at": f"{o.address}.Relation"})
            below = below if unlike(d, o, rows) else rows
        stray.extend(branches(o, o.address, c, more, [SECTIONS.get(k, k) for k in kids], len(below) if tree or below else None))

    with ThreadPoolExecutor(WORKERS) as pool:
        for _ in pool.map(lambda k: lab.safe(f"{pre}list.{k}", kind, k), dict.fromkeys(k for k, _ in d.order)):
            pass
        for _ in pool.map(lambda o: lab.safe(f"{pre}node.{o.kind}.{o.name}", one, o), d.objects):
            pass
    if d.objects:
        lab.add(f"{pre}node.branches", "Строки списков, заголовки и ветви карточек совпадают с выгрузкой", not stray and any(i["id"].startswith(f"{pre}node.") and i["status"] == "pass" for i in lab.checks), tool="view", param="at", cause="card-wrong", table="Описатели объектов", expected="вид, заголовок, адрес ветви и число узлов", actual="\n".join(stray[:12]))
    if d.name == "main":
        lab.safe("node.Configuration", configuration, lab, d)


def configuration(lab: Lab, d: Dump) -> None:
    """Карточка конфигурации: свойства и сколько объектов каждого вида. И карточка рабочей области: какие в ней наборы."""
    c = lab.view(d.conf.address)
    rows, props = c.data.get("branches") or [], deep(c.data.get("props"))
    mobile = [(x.findtext("{*}functionality"), x.findtext("{*}use") == "true") for x in d.conf.prop("UsedMobileApplicationFunctionalities")]
    want = {**{f"main:{k}": n for k, n in Counter(k for k, _ in d.order).items()}, "main:Module": 4, "объектов": len(d.order), "формат": ET.parse(d.root / d.conf.file).getroot().get("version"), "заголовок": True, "возможности": mobile}
    got = {**{str(b.get("at")): b["count"] for b in rows if b.get("count")}, "объектов": props.get("totalobjects"), "формат": props.get("format"), "заголовок": titled(d.conf, c.data.get("title")), "возможности": [(x.get("functionality"), x.get("use")) for x in props.get("usedmobileapplicationfunctionalities") or []]}    # вид без объектов показан с нулём
    odd = [f"{k}: в выгрузке {want.get(k)!r}, в ответе {got.get(k)!r}" for k in {**want, **got} if want.get(k) != got.get(k)]
    named = {k: k.lower() if k.lower() in props else ALIAS.get(k.lower(), "") for k in d.conf.scalars()}
    odd += [f"{k}: в выгрузке {v!r}, в ответе {props.get(named[k])!r}" for k, v in d.conf.scalars().items() if (named[k] in props or k in ("Name", "Version")) and not same(v, props.get(named[k]))]
    odd += [] if agree(free(d), props.get("support") or {}) else [f"support: {props['support']}"]
    odd += [f"{k}: ветвь повторена" for k, n in Counter(str(b.get("at")) for b in rows).items() if n > 1] + [f"чужая ветвь {b}" for b in rows if not re.fullmatch(r"main:(Configuration\.)?\w+", str(b.get("at")))]
    lab.add("node.Configuration", "Карточка конфигурации: свойства, виды и число объектов", c.ok and not odd, tool="view", param="at", cause="card-wrong", table="Описатели объектов", call=c, expected=f"объектов {len(d.order)}, у каждого вида своё число, свойства из XML", actual="\n".join(odd) if c.ok else "")
    c = lab.call("view", {})
    sets = [[s.get(k) for k in ("name", "kind", "path")] for s in c.data.get("sourceSets") or []]
    want_sets = [["main", "configuration", "src"], ["ext", "extension", "ext"]]
    lab.add("view.workspace", "view без адреса: наборы исходников рабочей области", c.ok and sets == want_sets, tool="view", param=None, cause="card-wrong", table="Описатели объектов", call=c, expected=want_sets, actual=sets if c.ok else "")


def branch(lab: Lab, pre: str, o: Node, k: str, nodes: list[Node], counts: dict[str, Any], stray: list[str]) -> None:
    at, tid = f"{o.address}.{SECTIONS.get(k, k)}", f"{pre}part.{o.kind}.{o.name}.{k}"
    want = [f"{at}.{n.name}" for n in nodes]
    c, items = lab.pages("view", {"at": at})
    got = [i.get("at") for i in items]
    ok = lab.add(tid, f"{o.kind}.{o.name}: {k} - полный список по порядку", c.ok and got == want, tool="view", param="at", cause="part-refused" if not c.ok else "part-wrong", table="Описатели объектов", call=c, expected=want, actual="" if not c.ok else got)
    if at in counts:
        n = counts[at]
        lab.add(f"{tid}.count", f"{o.kind}.{o.name}: счётчик ветви {k} верен", n == len(want) or n is None, tool="view", param="at", sev="minor", cause="count-wrong", table="Описатели объектов", call=c, expected=len(want), actual=n)
    if not ok:
        return
    stray.extend(f"{i['at']} в списке: {i.get('kind')} {i.get('title')!r}" for n, i in zip(nodes, items) if i.get("kind") != at.split(".")[-1] or not titled(n, i.get("title")))
    for n, i in zip(nodes, items):
        if n.props is None:
            continue
        c = part(lab, f"{tid}.{n.name}", n, i)
        if c.ok:
            stray.extend(branches(n, i["at"], c, {}))
            stray.extend(f"{i['at']}: ветви в списке {i['branches']}, в карточке {c.data.get('branches')}" for _ in "1" if "branches" in i and not twigs(i["at"], i["branches"] or [], c.data.get("branches") or []))
            card, got = c.data.get("props") or {}, deep(c.data.get("props"))
            stray.extend(f"{i['at']}: {x}" for x in filled(n, deep(i.get("props")) | got))
            stray.extend(f"{i['at']}: {x} {got[x.lower()]!r}, в выгрузке {v!r}" for x, v in n.scalars().items() if x not in ("Name", "Synonym", "FillValue") and x.lower() in got and not same(v, got[x.lower()]))
            stray.extend(f"{i['at']}: {x} в списке {v!r}, в карточке {card[x]!r}" for x, v in plain("items", i.get("props") or {}).items() if x in card and not agree(v, card[x]))


def part(lab: Lab, tid: str, n: Node, listed: dict[str, Any]) -> Call:
    c = lab.view(listed["at"])
    if not lab.add(tid, f"{n.kind} {n.name}: узел прочитан", c.ok, tool="view", param="at", cause="node-refused", table="Описатели объектов", call=c, expected="ok: true"):
        return c
    got = deep(c.data.get("props"))
    syn = nstr(n.prop("Synonym"))
    lab.add(f"{tid}.synonym", f"{n.kind} {n.name}: синоним", same(syn, got.get("synonym", syn)), tool="view", param="at", cause="props-wrong", table="Описатели объектов", call=c, expected=syn, actual=str(got.get("synonym")))
    if n.prop("Type") is not None:
        want, seen = variants(types(n.prop("Type"))), shown(got.get("type") if not isinstance(got.get("type"), str) else None)
        if not (seen is None and any("ype" in str(x) for x in c.data.get("limits") or []) and want and all(x in KIND.values() or "." in x for x in want)):
            real, told = rated(n.prop("Type"), got["type"]) if seen else ([], [])
            lab.add(f"{tid}.type", f"{n.kind} {n.name}: состав типа", seen == want and told == real, tool="view", param="at", cause="type-wrong", table="Описатели объектов", call=c, expected=[*want, *map(list, real)],
                    actual=[*seen, *map(list, told)] if seen is not None else {"type": got.get("type"), "limits": c.data.get("limits")})
    return c


def modules(lab: Lab, d: Dump) -> None:
    """Каждый модуль: методы, строки, сигнатура, экспорт, тексты."""
    pre = "" if d.name == "main" else f"{d.name}."

    def one(m: tuple[str, str, str]) -> None:
        at, path, text = m
        lines, want = text.split("\n"), methods(text)
        form = at.endswith(".Module.Form")    # что вызывает метод формы, записано в самой форме. У модуля объекта это события платформы, в эталоне их нет
        bound = handlers(ET.parse(d.root / path.replace("/Module.bsl", ".xml")).getroot(), at.removesuffix(".Module.Form")) if form else {}
        tid = f"{pre}module.{path.removesuffix('.bsl')}"
        c, items = lab.pages("view", {"at": f"{at}.Method"})
        got = [i["title"] for i in items]
        names = [w["name"] for w in want]
        if not lab.add(f"{tid}.methods", f"{path}: методы", c.ok and got == names, tool="view", param="at", sev="crit", cause="module-methods", table="Модули BSL", call=c, expected=names, actual="" if not c.ok else got):
            return
        wrong = []
        for w, i in zip(want, items):
            p = i["props"]
            sig = p.get("signature", "")
            top = w["line"]    # к методу относятся и комментарий, и директивы над ним
            while top and re.match(r"\s*(//|[&#])", lines[top - 1]):
                top -= 1
            code = re.sub(r"\s", "", re.sub(r"(?i)^\s*(Асинх|Async)\s+", "", "\n".join(lines[w["line"]:w["last"] + 1])))
            over = next((x.strip() for x in lines[top:w["line"]] if re.match(r"\s*&\w+\(", x)), None)    # чей метод расширяет этот
            say = "\n".join(re.sub(r"^\s*// ?", "", x) for x in lines[top:w["line"]] if re.match(r"\s*//", x))
            inside = [x[1] or "" for x in re.finditer(r"(?im)^\s*#(?:(?:Область|Region)\s+(\w+)|КонецОбласти|EndRegion)", "\n".join(lines[:w["line"]]))]
            seen = [(str(b.get("at") or "").removeprefix(f"{at}.Method.{w['name']}."), b.get("count")) for b in i.get("branches") or []]
            events = [tuple(h.get(k) for k in ("owner", "at", "event", "binding")) for h in p.get("handles") or []]
            calls = sorted((*x, "property") for x in bound.get(w["name"].lower(), [])) if form else events
            real = {"Body": w["last"] - top + 1, "Binding": len(calls) or None}    # Binding бывает и у метода без событий: когда именно, эталон не говорит
            odd = [x for n, x in enumerate(seen) if not re.fullmatch(r"\w+", x[0]) or real.get(*x) != x[1] or x[0] in dict(seen[:n])] + [f"нет {x}" for x in ("Body", *(["Binding"] if form and calls else [])) if x not in dict(seen)]
            facts = {"область": (AREAS.get(inside[-1]) if inside else None, p.get("area")), "ветви": ([], odd), "события": (calls, sorted(events, key=str) if form else events), "адрес": (f"{at}.Method.{w['name']}", i.get("at")), "узел": ("Method", i.get("kind")), "первая строка": (top + 1, p.get("line")), "колонка имени": (lines[w["line"]].find(w["name"]) + 1, p.get("nameColumn")), "описание": (say.strip(), str(p.get("doc") or "").strip()),
                     "поля описания": ([], [x for x in words(p.get("docFields")) if " ".join(x.split()) not in " ".join(say.split())]), "расширение": ((HOW.get(over.split("(")[0].lower()), over) if over else (None, None), tuple((p.get("extension") or {}).get(x) for x in ("kind", "directive"))),
                     "сигнатура": (True, bool(sig) and code.startswith(re.sub(r"\s", "", sig))), "экспорт": (w["export"], bool(p.get("export"))), "вид": (w["kind"], p.get("methodKind")), "строка имени": (w["line"] + 1, p.get("declarationLine")), "последняя строка": (w["last"] + 1, p.get("endLine")),
                     "параметры": (w["params"], [re.sub(r"(?i)^\s*(Знач|Val)\s+", "", x).split("=")[0].strip() for x in split(sig)])}
            wrong += [f"{w['name']}: {k} - в файле {a!r}, в ответе {b!r}" for k, (a, b) in facts.items() if a != b]
        lab.add(f"{tid}.facts", f"{path}: строки, параметры и экспорт методов", not wrong, tool="view", param="at", cause="module-facts", table="Модули BSL", call=c, expected="как в файле", actual="\n".join(wrong))
        c = lab.view(f"{at}.Body")
        big = len(text.encode()) > 12000
        if big:
            whole, lo, last_line = [], 1, len(text.rstrip("\n").split("\n"))
            hint = re.search(r"#L1-L(\d+)", str(c.r.get("next")))
            size = int(hint[1]) if hint else 100
            while lo <= last_line and len(whole) < 60:
                b = lab.view(f"{at}.Body#L{lo}-L{min(lo + size - 1, last_line)}")
                if not b.ok:    # диапазон великоват: отказ сам называет подходящий
                    hint = re.search(rf"#L{lo}-L(\d+)", str(b.r.get("next")))
                    hi = int(hint[1]) if hint else 0
                    b = lab.view(f"{at}.Body#L{lo}-L{hi}") if hi else b
                    if not b.ok:
                        break
                    whole.append(body(b).replace("\r\n", "\n"))
                    lo = hi + 1
                    continue
                whole.append(body(b).replace("\r\n", "\n"))
                lo += size
            seen = "\n".join(x.removesuffix("\n") for x in whole)
        else:
            seen = body(c) if c.ok else ""
        eq = seen.replace("\r\n", "\n").rstrip("\n") == text.rstrip("\n")
        lab.add(f"{tid}.body", f"{path}: текст модуля дословно", eq, tool="view", param="at", sev="crit", cause="module-body", table="Модули BSL", call=c, expected=f"{len(lines)} строк файла", actual="" if eq else first_diff(text, seen))
        bad, revs = [], {c.r.get("rev")}
        for w, i in zip(want[:12], items):
            b = lab.view(f"{i['at']}.Body")
            revs.add(b.r.get("rev"))
            if not b.ok:
                bad += [] if re.search(r"#L\d+-L\d+", str(b.r.get("next"))) else [f"{w['name']}: {b.r.get('summary')}"]    # длинный метод читают по частям
                continue
            t = body(b).replace("\r\n", "\n")
            if lines[w["line"]].strip() not in t or lines[w["last"]].strip() not in t.split("\n")[-2:][0] + t.split("\n")[-1]:
                bad.append(f"{w['name']}: {t[:160]!r}")
        bad += [f"разный rev у одного модуля: {sorted(map(str, revs))}"] if len(revs - {None}) > 1 else []
        lab.add(f"{tid}.texts", f"{path}: тексты методов", not bad, tool="view", param="at", cause="module-body", table="Модули BSL", expected="от объявления до конца метода", actual="\n".join(bad))

    with ThreadPoolExecutor(WORKERS) as pool:
        for _ in pool.map(lambda m: lab.safe(f"{pre}module.{m[1]}", one, m), list(d.modules())):
            pass


def split(sig: str) -> list[str]:
    inner = sig[sig.find("(") + 1:sig.rfind(")")] if "(" in sig else ""
    return [x for x in re.sub(r'"[^"]*"', '""', inner).split(",")] if inner.strip() else []


def body(c: Call) -> str:
    """Текст приходит отдельным блоком после конверта JSON."""
    t = c.r.get("_text", "")
    return t.split("\n", 1)[1] if "\n" in t else ""


def first_diff(a: str, b: str) -> str:
    for n, (x, y) in enumerate(zip(a.split("\n"), b.split("\n")), 1):
        if x != y:
            return f"строка {n}: в файле {x[:200]!r}, в ответе {y[:200]!r}"
    return f"длина: в файле {len(a)}, в ответе {len(b)}"


def addresses(lab: Lab, d: Dump) -> None:
    """Адреса, которые view отдаёт в связях, должны открываться."""
    dead, c, wrong = {}, None, []
    for o in ("Catalog.Контрагенты", "Document.ЗаказПокупателя", "Task.ЗадачаИсполнителя", "ExchangePlan.Филиалы"):
        r, items = lab.pages("view", {"at": f"main:{o}.Relation"})
        wrong += [] if r.ok else [f"{o}: {r.r.get('summary')}"]
        wrong += [f"{o}: {x}" for x in unlike(d, d.by[f"main:{o}"], items).split("\n") if x]
        for i in items:
            if not i.get("at"):
                if i.get("relation") != "source" or not i.get("kind"):    # без адреса бывает только источник подписки: вид целиком или uuid типа
                    dead[f"строка без адреса у {o}"] = json.dumps(i, ensure_ascii=False)
            elif not (c := lab.view(i["at"])).ok:
                dead[i["at"]] = f"связь {i.get('relation')} объекта {o}: {i['at']} → {c.r.get('summary')}"
    lab.add("view.relations.open", "Адреса из ветви Relation открываются", not dead, tool="view", param="at", cause="dead-address", table="Описатели объектов", call={"tool": "unica.view", "args": {"at": next(iter(dead), "main:Catalog.Контрагенты.Relation")}}, expected="ok: true", actual="\n".join(dead.values()))
    lab.add("view.relations.rows", "Ветвь Relation перечисляет связи из выгрузки", not wrong, tool="view", param="at", cause="card-wrong", table="Описатели объектов", call=r, expected="связи из описателя, состава плана обмена и подсистем", actual="\n".join(wrong))


def heads(lab: Lab) -> None:
    """Заголовки всех удачных ответов основного сервера и числа всех удачных ответов apply."""
    wrote = {k: x for k, x in lab.heads.items() if k.startswith("apply ")}
    odd, bad = [x for x in wrote.values() if x], [x for k, x in lab.heads.items() if x and k not in wrote]
    lab.add("apply.counts", "Ответ apply сходится со своим планом, со списком changed и с числом операций", bool(wrote) and not odd, tool="apply", param="ops", cause="apply-counts", table="Описатели объектов", expected="effects - строк в changed, operationCount - операций в плане, адреса без повторов, исполнено то же, что обещал план; ok и isError говорят об одном, у отказа результата нет", actual="\n".join(odd[:12]))
    lab.add("view.heads", "Заголовок ответа называет спрошенный узел и верное число строк", len(lab.heads) > len(wrote) and not bad, tool="view", param="at", cause="card-wrong", table="Описатели объектов", expected="тот же адрес, его вид, total и offset по числу строк; ok и isError говорят об одном, у отказа результата нет", actual="\n".join(bad[:12]))
