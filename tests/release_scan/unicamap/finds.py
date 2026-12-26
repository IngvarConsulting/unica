"""Поиск, ссылки, граф вызовов, перевод путей и сравнение - против прямого чтения файлов."""

from __future__ import annotations

import json
import re
import time
import xml.etree.ElementTree as ET
from collections import Counter
from collections.abc import Iterator
from concurrent.futures import ThreadPoolExecutor
from itertools import zip_longest
from pathlib import Path
from typing import Any

from .bsltext import strip
from .integrity import REF, SET, TYPE
from .lab import Call, Lab, plain, show
from .reads import SECTIONS, WORKERS, agree, off
from .truth import FOLDER, MD, RU, V8, XR, Dump, Node, methods, tag

TEXTS = [("ОкруглитьСумму", {}), ("округлитьсумму", {"ignoreCase": True}), ("Возврат", {}), (r"Окр\w+\(", {"regex": True}), (r"(?i)процедура\s+при", {"regex": True}), ("КонецФункции", {}), ("НетТакогоТекста", {}), ('"USD"', {}),
         ("Процедура", {"scope": "main:CommonModule.Цены"}), ("Возврат", {"scope": "main:CommonModule"}), ("Возврат", {"scope": "ext:Configuration"}), ("&НаКлиенте", {}), ("\t\tЕсли", {})]


def spans(text: str) -> list[tuple[int, int, str]]:
    """Метод вместе с директивами над объявлением: (первая строка, последняя, имя), строки с единицы."""
    lines, out = text.split("\n"), []
    for m in methods(text):
        top = m["line"]
        while top and re.match(r"\s*[&#]", lines[top - 1]):
            top -= 1
        out.append((top + 1, m["last"] + 1, m["name"]))
    return out


def hits(mods: list[tuple[str, str, str]], q: str, more: dict[str, Any]) -> list[dict[str, Any]]:
    """Строки ответа, которые обязан дать поиск текста."""
    out, scope = [], more.get("scope", "")
    for at, _, t in mods:
        if scope and not (at.startswith(scope.removesuffix("Configuration")) if scope.endswith("Configuration") else at == scope or at.startswith(scope + ".")):
            continue
        rx = re.compile(q if more.get("regex") else re.escape(q), re.I if more.get("ignoreCase") else 0)
        inside = spans(t) if rx.search(t) else []
        for ln, line in enumerate(t.split("\n"), 1):
            for m in rx.finditer(line):
                name = next((f".Method.{n}" for a, b, n in inside if a <= ln <= b), "")
                out.append({"at": f"{at}{name}.Body#L{ln}", "line": ln, "column": m.start() + 1, "snippet": line, "scope": scope or at.split(":")[0] + ":Configuration", "in": at})
    return out


def text(lab: Lab, dumps: list[Dump]) -> None:
    mods = [m for d in dumps for m in d.modules()]
    plain = lambda rows: [{k: v for k, v in x.items() if k != "in"} for x in rows]  # noqa: E731
    def totals(want: list[dict[str, Any]], c: Call, more: dict[str, Any]) -> str:
        by, kinds = Counter(x["in"] for x in want), {}
        for at, k in by.items():
            kinds.setdefault(at.split(":")[1].split(".")[0], []).append(k)
        tot, cov = c.data.get("totals") or {}, c.data.get("fileCoverage") or {}
        real = {"matches": len(want), "files": len(by), "прочитано до конца": not c.r.get("cursor"), "не прочитано файлов": 0}
        # строки трёх видов сверяются порознь: поле, известное в одном виде, в другом может быть новым сведением
        return "\n".join(filter(None, (
            off([real], [{"matches": tot.get("matches"), "files": tot.get("files"), "прочитано до конца": cov.get("complete"), "не прочитано файлов": cov.get("uncovered")}]),
            off(({"at": at, "matches": k} for at, k in by.items()), tot.get("modules") or []),
            off(({"kind": k, "matches": sum(v), "files": len(v)} for k, v in kinds.items()), [{**v, "kind": k} for k, v in (tot.get("kinds") or {}).items() if isinstance(v, dict)]))))
    for n, (q, more) in enumerate(TEXTS, 1):
        want = hits(mods, q, more)
        c, got = lab.pages("search", {"query": q, "limit": 50, **more}, "matches")
        bad = off(plain(want), got)
        lab.add(f"search.text.{n}", f"Поиск текста {q!r} {more or ''}: все вхождения", c.ok and not bad, tool="search", param="regex" if more.get("regex") else "ignoreCase" if "ignoreCase" in more else "scope" if "scope" in more else "query", cause="search-text", table="Модули BSL", call=c, expected=f"{len(want)} вхождений: метод, строка, колонка и текст строки", actual=bad if c.ok else "")
        if c.ok:
            bad = totals(want, c, more)
            lab.add(f"search.text.{n}.totals", f"Поиск текста {q!r}: totals верен", not bad, tool="search", param="query", cause="search-text", table="Модули BSL", call=c, expected=f"{len(want)} вхождений: файлы, виды и модули сосчитаны", actual=bad)
    want = hits(mods, "Возврат", {})
    for lim in (1, 3, 50):
        c, got = lab.pages("search", {"query": "Возврат", "limit": lim}, "matches")
        bad = off(plain(want), got) + (totals(want, c, {}) if c.ok else "")
        lab.add(f"search.pages.{lim}", f"Поиск страницами по {lim}: ничего не потеряно и не повторено", c.ok and not bad, tool="search", param="cursor", cause="paging", table="Модули BSL", call=c, expected=f"{len(want)} вхождений", actual=bad)


def nodes(d: Dump) -> list[tuple[str, str, str, list[str]]]:
    """Все именованные узлы: адрес, вид, имя и синонимы. У предопределённого элемента вместо синонима наименование."""
    out = []

    def go(n: Node, at: str, kind: str) -> None:
        out.append((at, kind, n.name, [s.text for s in n.e.iterfind(f"{MD}Properties/{MD}Synonym//{V8}content") if s.text]))
        for c in n.children():
            if c.name:
                k = SECTIONS.get(c.kind, c.kind)
                go(c, f"{at}.{k}.{c.name}", k)
    for o in d.objects:
        go(o, o.address, o.kind)
        f = d.root / o.file.removesuffix(".xml") / "Ext/Predefined.xml"
        out += [(f"{o.address}.PredefinedItem.{n}", "PredefinedItem", n, [s for s in [x.findtext("{*}Description")] if s]) for x in (ET.parse(f).getroot().iter() if f.exists() else ()) if tag(x) == "Item" and (n := x.findtext("{*}Name"))]
    return out


def walk(d: Dump) -> list[tuple[str, str, str]]:
    return [x[:3] for x in nodes(d)]


def placed(d: Dump) -> dict[str, str]:
    """Файл объекта или его части → адрес владельца."""
    back, out = {v: k for k, v in FOLDER.items()}, {}
    for f in sorted(d.root.rglob("*"), key=Path.as_posix):
        p = f.relative_to(d.root).as_posix().split("/")
        if f.is_file() and p[0] in back:
            s = [x.removesuffix(".xml") for x in p]
            out["/".join(p)] = f"{d.name}:{back[p[0]]}.{s[1]}" + "".join(f".{a[:-1]}.{n}" for a, n in zip(s[2::2], s[3::2]) if a in ("Forms", "Templates", "Commands", "Subsystems", "Tables", "Recalculations"))
    return out


def known(at: Any, real: Any) -> bool:
    """Адрес есть в выгрузке целиком. Внутри формы и макета имён в описателе нет: там адрес обязан хотя бы разбираться."""
    if at in real:
        return True
    head, *tail = str(at).rsplit(".", 2)
    return len(tail) == 2 and all(re.fullmatch(r"\w+", x) for x in tail) and (tail[0] == "Module" or bool(re.search(r"\.(Form|Template)\.", head))) and known(head, real)


def names(lab: Lab, d: Dump, *more: Dump) -> None:
    """Каждый узел должен находиться по своему точному имени. Проверяется по видам."""
    real = {a: a.split(":")[1].split(".")[-2:][0] for x in (d, *more) for a in (x.conf.address, *(w[0] for w in walk(x)), *placed(x).values())}    # адрес → вид
    also = {a: s for x in (d, *more) for a, _, _, s in nodes(x)}
    alien: dict[str, str] = {}
    asked: dict[str, set[str]] = {}
    deaf: set[str] = set()    # виды узлов, которых поиск не знает: у каждого своя проверка
    kinds: dict[str, list[tuple[str, str]]] = {}
    group = lambda a, k: k if a.count(".") == 1 or k not in RU else f"{k} вложенный"  # noqa: E731
    for a, k, n in walk(d):
        kinds.setdefault(group(a, k), []).append((a, n))

    def judge(q: str, c: Call, got: list[dict[str, Any]], every: bool = True) -> None:
        """Каждая строка ответа: узел есть, вид, заголовок и причина верны, второй раз он не назван."""
        def whole(m: dict[str, Any]) -> bool:
            at, why = m.get("at"), str(m.get("reason"))
            name, syn = str(at).split(".")[-1], also.get(at) or []
            title = [name, *syn] if str(at).count(".") > 1 else syn[:1] or [name]    # у объекта заголовок - синоним, у его части бывает и имя
            fits = {"name": q.lower() in name.lower(), "synonym": any(q.lower() in x.lower() for x in (str(m.get("title")), *syn)), "address": True, "exportPath": True}.get(why, bool(re.fullmatch(r"nearest:(name|synonym|address|exportPath)", why)))
            return at in real and real[at] == m.get("kind") and (at.endswith(":Configuration") or m.get("title") in title) and fits
        alien.update({f"{m.get('at')} ({m.get('kind')}, {m.get('title')}, {m.get('reason')})": q for m in got if not whole(m)})
        alien.update({f"повтор {at}": q for at, k in Counter(m.get("at") for m in got).items() if k > 1})
        if c.ok and c.data.get("approximate") is not (bool(got) and all(str(m.get("reason")).startswith("nearest:") for m in got)):
            alien[f"approximate: {c.data.get('approximate')}"] = q
        for at, x in (c.data.get("pathNodes") or {}).items():    # путь к найденному: конфигурация, вид, объект
            top, address, p = str(at).partition(":")
            if not address:    # не адрес, а новое сведение
                continue
            p = p.split(".")
            want = {"kind": p[0], "type": "root"} if p == ["Configuration"] else {"kind": p[0], "type": "collection", "parent": f"{top}:Configuration"} if len(p) == 1 else {"kind": p[0], "type": "object", "parent": f"{top}:{p[0]}", "name": p[1]}
            if len(p) < 3 and {k: v for k, v in x.items() if k in ("kind", "type", "parent", "name")} != want or len(p) == 2 and at not in real:
                alien[f"pathNodes {at}: {x}"] = q
        if every:    # с отбором по виду в ответе не все
            asked[q] = {m.get("at") for m in got} if c.ok else set()

    def one(k: str) -> None:
        lost, last = [], None
        for a, n in kinds[k][:4]:
            c, got = lab.pages("search", {"corpus": "names", "query": n, "limit": 50}, "matches", limit=8)
            last = c
            judge(n, c, got)
            if a not in [m.get("at") for m in got]:
                lost.append(f"{a}: " + (f"покрытие complete={(c.data.get('sourceCoverage') or {}).get('complete')}, первые ответы {[m.get('at') for m in got[:3]]}" if c.ok else show(c.r)))
                deaf.add(k)
        lab.add(f"search.names.{k.replace(' ', '.')}", f"Поиск по имени находит: {k}", not lost, tool="search", param="corpus", cause="search-names", table="Имена и синонимы", call=last, expected=f"адрес узла вида {k}", actual="\n".join(lost))
    with ThreadPoolExecutor(WORKERS) as ex:
        list(ex.map(lambda k: lab.safe(f"search.names.{k}", one, k), kinds))
    for q, want, args in (("Заказ клиента", "main:Document.ЗаказПокупателя", {}), ("Договоры контрагентов", "main:Catalog.Договоры", {}), ("Розничная цена", "main:Enum.ВидыЦен.EnumValue.Розничная", {}), ("договоры", "main:Catalog.Договоры", {}),
                          ("Склад", "main:Catalog.Склады", {"kind": "Catalog"}), ("оговор", "main:Catalog.Договоры", {"match": "nameContains"})):
        c, got = lab.pages("search", {"corpus": "names", "query": q, **args}, "matches", limit=8)
        judge(q, c, got, "kind" not in args)
        at = [m.get("at") for m in got]
        lab.add(f"search.names.q.{q.replace(' ', '_')}", f"Поиск имён: «{q}» {args or ''}", want in at and all(m.get("kind") == args.get("kind", m.get("kind")) and ("match" not in args or m.get("reason") == "name") for m in got), tool="search", param=next(iter(args), "query"), cause="search-names", table="Имена и синонимы", call=c, expected=want, actual=at[:8])
    lab.add("search.alien.names", "Поиск по имени показывает только узлы из выгрузки", any(asked.values()) and not alien, tool="search", param="corpus", cause="search-alien", table="Имена и синонимы", expected="каждый адрес есть в выгрузке, вид, заголовок и причина верны", actual="\n".join(f"{a} по запросу «{n}»" for a, n in sorted(alien.items())[:12]))
    def meant(q: str, x: Dump, a: str, n: str) -> bool:
        """Узел обязан быть в ответе: запрос есть в его имени либо запрос - полное имя его объекта. Части объекта поиск находит по пути."""
        return q.lower() in n.lower() or any(o.name.lower() == q.lower() and a.startswith(f"{o.address}.") for o in x.objects)
    lost: dict[str, list[str]] = {}
    heard: set[str] = set()    # виды, у которых что-то найдено по пути либо не найдено по имени
    for x, a, k, n in [(x, *w) for x in (d, *more) for w in walk(x)]:
        k, gone = group(a, k), lost.setdefault(group(a, k), [])
        for q in (q for q, seen in asked.items() if seen and meant(q, x, a, n)):
            if a not in asked[q]:
                gone.append(f"{a} по запросу «{q}»")
            if (a in asked[q]) != (q.lower() in n.lower()):
                heard.add(k)
    for k in sorted(lost.keys() - deaf):    # вид, которого раньше поиск не знал, он может находить только по его имени: сверять путь не с чем. У знакомого вида это пропавшая проверка, и выпуск она остановит
        lab.add(f"search.names.{k.replace(' ', '.')}.whole", f"Поиск по имени показывает все узлы с таким именем и все части объекта с таким именем: {k}", None if lost[k] and k not in heard else any(asked.values()) and not lost[k], tool="search", param="corpus", cause="no-path" if lost[k] and k not in heard else "search-names", table="Имена и синонимы", expected="каждый узел, в имени или в пути которого есть запрос", actual="\n".join(lost[k][:20]))


def mentions(d: Dump) -> dict[str, set[tuple[str, str]]]:
    """Объект → кто на него ссылается: адрес узла и его свойство. По XML описателей, форм, прав и состава."""
    out: dict[str, set[tuple[str, str]]] = {}

    def leaf(e: ET.Element, at: str, prop: str) -> None:
        for x in e.iter():
            for t in (x.get("ref", ""), "" if len(x) or tag(x) in ("content", "Comment", "query", "Name", "expression") else (x.text or "").strip()):
                if t and len(t) < 300 and (m := TYPE.match(t) or SET.match(t) or REF.match(t)):
                    k = {"Characteristic": "ChartOfCharacteristicTypes"}.get(m[1], m[1])
                    if k in FOLDER:
                        out.setdefault(f"{k}.{m[2]}", set()).add((at, prop))
                elif t and (m := re.fullmatch(r"cfg:(\w+?)(Ref|Object|RecordSet|Manager)", t)):    # все объекты вида; AnyIB - любого
                    out.setdefault(m[1], set()).add((at, prop))

    def node(n: Node, at: str) -> None:
        if n.e.find(f"{MD}InternalInfo/{XR}GeneratedType") is not None:
            out.setdefault(".".join(at.split(":")[1].split(".")[:2]), set()).add((at, "GeneratedType"))
        for p in n.props if n.props is not None else ():
            leaf(p, at, tag(p))
        for c in n.children():
            node(c, f"{at}.{SECTIONS.get(c.kind, c.kind)}.{c.name}")
    for rel, at in placed(d).items():
        if rel.endswith(".xml"):
            root = ET.parse(d.root / rel).getroot()
            if tag(root) == "MetaDataObject":
                node(Node(root[0], at, rel), at)
            else:
                leaf(root, at, rel.split("/")[-1].removesuffix(".xml"))
    return out


STEMS = {"Catalog": "Справочник", "Document": "Документ", "Enum": "Перечислени", "Constant": "Констант", "InformationRegister": "Регистры?Сведений", "AccumulationRegister": "Регистры?Накопления"}    # менеджеры, типы и таблицы запроса


def lines(d: Dump, name: str) -> set[tuple[str, int]]:
    """Строки модулей, где объект назван в коде или в тексте запроса. Комментарии не в счёт."""
    k, n = name.split(".")
    pat = rf"(?i)(?<!\w){STEMS[k]}\w*\.{n}\b" if k in STEMS else rf"(?i)(?<![\w.]){n}\." if k == "CommonModule" else r"(?!)"
    return {(at, i) for at, _, t in d.modules() for i, line in enumerate(t.split("\n"), 1) if re.search(pat, line if line.split("//")[0].count('"') % 2 else line.split("//")[0])}


def references(lab: Lab, d: Dump, *more: Dump) -> None:
    """Кто ссылается на объект: по XML всех описателей, форм и прав."""
    real = {a for x in (d, *more) for a in (x.conf.address, *(w[0] for w in walk(x)), *placed(x).values())}
    refs = mentions(d)
    calls = {(at, p, m[1]) for o in d.objects if o.props is not None for p in ("Handler", "MethodName") if (m := re.match(r"CommonModule\.(\w+)\.\w+$", o.props.findtext(f"{MD}{p}") or "")) for at in [o.address]}
    alien: dict[str, str] = {}
    found = []

    def fits(name: str, code: set[tuple[str, int]], g: dict[str, Any]) -> bool:
        """Такая ссылка в выгрузке есть."""
        at, area, prop = str(g.get("at")), g.get("area"), g.get("property")
        if area == "modules":
            return (at, g.get("line")) in code
        if area == "templates" or area == "forms" and "property" not in g:    # внутрь форм и макетов описатели не заглядывают: проверен только адрес
            return at.startswith(f"{d.name}:") and at.count(".") > 1 and type(g.get("line")) is int and known(at, real)
        return area in ("properties", "forms") and (any((at, prop) in refs.get(k, ()) for k in (name, name.split(".")[0], "AnyIB")) or name.startswith("CommonModule.") and (at, prop, name.split(".")[1]) in calls)

    def one(o: Node) -> None:
        name = o.address.split(":")[1]
        c, got = lab.pages("search", {"corpus": "references", "at": o.address, "limit": 50}, "matches")
        code, want = lines(d, name), {}
        got = [m if isinstance(m, dict) else {} for m in got]
        for at, prop in refs[name]:
            want.setdefault(".".join(at.split(":")[1].split(".")[:2]), set()).add((at, prop))
        if code:
            want["Module"] = code
        seen = {(m.get("at"), m.get("line" if m.get("area") == "modules" else "property")) for m in got}
        mine = {x for x in seen if str(x[0]).split(".")[:2] == o.address.split(".") and isinstance(x[1], str)} if all(m.get("area") in ("properties", "forms", "modules", "templates") for m in got) else set()    # сам на себя: порождаемые типы, основная форма
        if mine or name in want:
            own = want.pop(name, set())
            lab.add(f"search.refs.{name}.{name}", f"Ссылки на {name}: он сам", mine == own, tool="search", param="corpus", cause="refs-own", table="Ссылки", call=c, expected=sorted(f"{at} ({p})" for at, p in own), actual=sorted(f"{at} ({p})" for at, p in mine) if c.ok else "")
        found.extend(got)
        alien.update({json.dumps(m, ensure_ascii=False): name for m in got if (m.get("at"), m.get("property")) not in mine and not fits(name, code, m)})
        alien.update({f"повтор {x}": name for x, n in Counter(json.dumps([m.get(k) for k in ("at", "area", "property", "line")], ensure_ascii=False) for m in got).items() if n > 1})    # та же ссылка с другим полем - тоже повтор
        for src, rows in want.items():
            lab.add(f"search.refs.{name}.{src}", f"Ссылки на {name}: {src}", rows <= seen, tool="search", param="corpus", cause="refs-lost", table="Ссылки", call=c, expected=sorted(f"{at} ({p})" for at, p in rows), actual=f"coverage {c.data.get('sourceCoverage')}; нет {sorted(f'{at} ({p})' for at, p in rows - seen)}" if c.ok else "")
    with ThreadPoolExecutor(WORKERS) as ex:
        list(ex.map(lambda o: lab.safe(f"search.refs.{o.address}", one, o), [o for o in d.objects if any(at.split(".")[:2] != o.address.split(".") for at, _ in refs.get(o.address.split(":")[1], ()))]))
    lab.add("search.alien.refs", "Поиск ссылок показывает только ссылки из выгрузки, каждую один раз", bool(found) and not alien, tool="search", param="corpus", cause="search-alien", table="Ссылки", expected="адрес, свойство и строка есть в выгрузке", actual="\n".join(f"{a} в ссылках на {n}" for a, n in sorted(alien.items())[:20]))


GRAPH = 300    # секунд на построение графа и указателя символов вместе


def graph(lab: Lab, d: Dump) -> None:
    """Прямые вызовы «Модуль.Метод()» и вызовы внутри модуля: обе стороны ребра."""
    mods = list(d.modules())
    common = {at.split(".")[1].lower(): (at, t) for at, _, t in mods if at.startswith(f"{d.name}:CommonModule.")}
    decl = {at: {m["name"].lower(): m for m in methods(t)} for at, _, t in mods}
    edges: dict[tuple[str, str], set[str]] = {}
    fake: dict[tuple[str, str], set[str]] = {}    # слева от точки не модуль, а параметр или переменная с его именем
    for at, _, t in mods:
        clean = strip(t).split("\n")
        for m in methods(t):
            chunk = "\n".join(clean[m["line"]:m["last"] + 1])
            local = {p.lower() for p in m["params"]} | {x.lower() for x in re.findall(r"(?m)^\s*(?:Перем\s+)?(\w+)\s*=", chunk)}
            for x in re.finditer(r'(\w+)\s*=\s*(?:\w+\.)?ОбщийМодуль\("(\w+)"\)', "\n".join(t.split("\n")[m["line"]:m["last"] + 1])):    # модуль через переменную
                for y in re.finditer(rf"\b{x[1]}\.(\w+)\s*\(", chunk):
                    at2 = common.get(x[2].lower(), ("",))[0]
                    if y[1].lower() in decl.get(at2, {}):
                        edges.setdefault((at2, decl[at2][y[1].lower()]["name"]), set()).add(f"{at}.Method.{m['name']}")
            for x in re.finditer(r"(?<![\w.])(?:(\w+)\.)?(\w+)\s*\(", chunk.split("\n", 1)[-1]):
                own, name = x[1], x[2]
                if own is None and name.lower() in decl[at] and name.lower() != m["name"].lower():
                    edges.setdefault((at, decl[at][name.lower()]["name"]), set()).add(f"{at}.Method.{m['name']}")
                elif own and own.lower() in common and name.lower() in decl[common[own.lower()][0]]:
                    (fake if own.lower() in local else edges).setdefault((common[own.lower()][0], decl[common[own.lower()][0]][name.lower()]["name"]), set()).add(f"{at}.Method.{m['name']}")
    end = time.monotonic() + GRAPH
    for _ in range(2 * GRAPH):
        c = lab.view(f"{d.name}:CommonModule.Цены.Method.Курс.Caller")
        if (c.data.get("props") or {}).get("callGraph") == "ready" or not c.ok or time.monotonic() > end:
            break
        time.sleep(0.5)
    lab.add("graph.ready", "Граф вызовов построен", (c.data.get("props") or {}).get("callGraph") == "ready", tool="view", param="at", cause="graph", table="Граф вызовов", call=c, expected="callGraph: ready")

    def one(e: tuple[tuple[str, str], set[str]]) -> None:
        (at, name), want = e
        c, items = lab.pages("view", {"at": f"{at}.Method.{name}.Caller"})
        got = {i.get("at") for i in items}
        tid = f"graph.{at.split(':')[1]}.{name}"
        for w in sorted(want):
            lab.add(f"{tid}.{w.split(':')[1]}", f"Кто вызывает {at.split(':')[1]}.{name}: {w.split(':')[1]}", w in got, tool="view", param="at", cause="graph-lost", table="Граф вызовов", call=c, expected=w, actual=sorted(map(str, got)) if c.ok else "")
        if odd := fake.get((at, name), set()) - want:
            lab.add(f"{tid}.local", f"Кто вызывает {at.split(':')[1]}.{name}: параметр с именем модуля - не модуль", c.ok and not got & odd, tool="view", param="at", cause="graph-extra", table="Граф вызовов", call=c, expected=sorted(want), actual=f"лишние: {sorted(got & odd)}" if c.ok else "")
        extra = [*(got - want - odd), *(f"повтор {x}" for x, n in Counter(str(i.get("at")) for i in items).items() if n > 1)]
        lab.add(f"{tid}.extra", f"Кто вызывает {at.split(':')[1]}.{name}: лишних нет", c.ok and not extra, tool="view", param="at", cause="graph-extra", table="Граф вызовов", call=c, expected=sorted(want), actual=f"лишние: {sorted(map(str, extra))}" if c.ok else "")
    with ThreadPoolExecutor(WORKERS) as ex:
        list(ex.map(lambda e: lab.safe(f"graph.{e[0]}", one, e), edges.items()))
    c, got = lab.pages("search", {"query": "Пересчитать", "role": "symbol"}, "matches")
    for _ in range(2 * GRAPH):
        if c.ok or time.monotonic() > end:
            break
        time.sleep(0.5)
        c, got = lab.pages("search", {"query": "Пересчитать", "role": "symbol"}, "matches")
    lab.add("search.symbol", "Поиск по символам находит метод", c.ok and "CommonModule.Цены" in str(got), tool="search", param="role", cause="symbol", table="Граф вызовов", call=c, expected="main:CommonModule.Цены.Method.Пересчитать")


# части объекта, которым принадлежит файл из Ext: назвать можно и владельца, и саму часть
PARTS = {"Predefined.xml": ("PredefinedItem",), "Rights.xml": ("Right",), "Schedule.xml": ("Schedule",), "Content.xml": ("Relation", "Content"), "Package.bin": ("Namespace", "Type", "Property")}


def resolve(lab: Lab, dumps: list[tuple[Dump, str]]) -> None:
    """Каждый файл выгрузки → адрес, каждый объект и метод → файл и строки."""
    for d, root in dumps:
        want, pre = placed(d), "" if d.name == "main" else "ext."
        own = {path: at for at, path, _ in d.modules()}    # у модуля адрес один, вместе с ролью
        fine, wrong = 0, []
        c = None
        for i in range(0, len(want), 40):
            part = list(want)[i:i + 40]
            c = lab.call("resolve", {"paths": [root + x for x in part]})
            for x, it in zip_longest(part, c.data.get("items") or []):
                if not x:
                    wrong.append(f"лишняя строка: {it}")
                    continue
                it = it or {"code": "", "message": "нет в ответе" if c.ok else c.r.get("summary")}
                lab.add(f"resolve.{pre}file.{x}", f"Файл переводится в адрес: {x}", "code" not in it, tool="resolve", param="paths", cause="resolve-lost", table="Раскладка файлов", call=c, expected=want[x], actual=it.get("message") or "")
                if "code" in it:
                    continue
                at = str(it.get("at"))
                fits = [own[x]] if x in own else [want[x], *(f"{want[x]}.{s}" for s in ("Metadata", *PARTS.get(x.split("/")[-1], ())))]
                kind = (p := at.split(":")[-1].split("."))[-1 if len(p) % 2 else -2]
                if at not in fits:
                    wrong.append(f"{x}: {at}, ожидался {' или '.join(fits)}")
                elif it.get("kind") != kind and (kind, it.get("kind")) != ("CommonForm", "Form"):
                    wrong.append(f"{x}: {at} назван {it.get('kind')}")
                fine += 1
        lab.add(f"resolve.{pre}right", "Адрес файла верен", fine > 0 and not wrong, tool="resolve", param="paths", cause="resolve-wrong", table="Раскладка файлов", call=c, expected="адрес владельца", actual="\n".join(wrong[:20]))
        for o in d.objects[::3]:
            c = lab.call("resolve", {"at": o.address})
            lab.add(f"resolve.at.{o.address.split(':')[1]}" if d.name == "main" else f"resolve.at.ext.{o.address.split(':')[1]}", f"Путь объекта {o.address}", c.ok and (c.data.get("lines") or {}).get("state") == "notLineBased" and c.data.get("path") in (o.file, o.file.removesuffix(".xml"), o.file.removesuffix(".xml") + "/Ext/Module.bsl", o.file.removesuffix(".xml") + "/Ext/Form.xml"), tool="resolve", param="at", cause="resolve-wrong", table="Раскладка файлов", call=c, expected=o.file, actual=c.data.get("path") or "")
        bad, c = [], None
        for at, path, t in d.modules():
            ms = methods(t)
            if not ms:
                continue
            probe = [(m, ln) for m in ms[:6] for ln in {m["line"] + 1, m["last"] + 1}]
            c = lab.call("resolve", {"paths": [f"{root}{path}:{ln}" for _, ln in probe]})
            bad += [f"{path}:{p[1] if p else ' лишняя строка'}: {(it or {}).get('at')}" for p, it in zip_longest(probe, c.data.get("items") or []) if not p or not it or (it.get("at"), it.get("kind"), it.get("line")) != (f"{at}.Method.{p[0]['name']}", "Method", "inMethod")]
            r = lab.call("resolve", {"at": f"{at}.Method.{ms[0]['name']}"})
            ln = r.data.get("lines") or {}
            top = ms[0]["line"]    # директивы над объявлением относятся к методу
            while top and re.match(r"\s*[&#]", t.split("\n")[top - 1]):
                top -= 1
            if (r.ok, r.data.get("path"), ln.get("state"), ln.get("from"), ln.get("to")) != (True, path, "range", top + 1, ms[0]["last"] + 1):
                bad.append(f"{at}.Method.{ms[0]['name']}: {r.data.get('path')} {ln}, в файле {path} {top + 1}-{ms[0]['last'] + 1}")
        lab.add(f"resolve.{pre}lines", "Строка модуля → метод и обратно", not bad, tool="resolve", param="paths", cause="resolve-wrong", table="Модули BSL", call=c, expected="метод, которому принадлежит строка", actual="\n".join(bad[:15]))


def gaps(a: Any, b: Any, path: str = "") -> Iterator[tuple[str, Any, Any]]:
    """Чем различаются две карточки: путь и обе стороны."""
    if isinstance(a, dict) and isinstance(b, dict):
        for k in a.keys() | b.keys():
            yield from gaps(a.get(k), b.get(k), f"{path}/{k}")
    elif isinstance(a, list) and isinstance(b, list):
        for n, (x, y) in enumerate(zip_longest(a, b)):
            yield from gaps(x, y, f"{path}/{n}")
    elif a != b:
        yield path, a, b


def diffs(lab: Lab, d: Dump) -> None:
    for o in d.objects[::4]:
        c = lab.call("diff", {"left": o.address, "right": o.address})
        lab.add(f"diff.same.{o.kind}.{o.name}", f"Объект равен самому себе: {o.kind}.{o.name}", c.ok and c.data.get("equal") is True and not c.data.get("changes") and not c.data.get("truncated"), tool="diff", param="left", cause="diff-wrong", table="Описатели объектов", call=c, expected="equal: true")
    a, b = "main:Catalog.Контрагенты", "main:Catalog.Склады"
    full, all_ = lab.pages("diff", {"left": a, "right": b, "limit": 50}, "changes")
    _, small = lab.pages("diff", {"left": a, "right": b, "limit": 2}, "changes")
    lab.add("diff.pages", "Сравнение страницами по 2 равно сравнению целиком", full.ok and plain("changes", small) == plain("changes", all_) and len(all_) > 5 and full.data.get("equal") is False and bool(full.data.get("truncated")) == bool(full.r.get("cursor")), tool="diff", param="cursor", cause="paging", table="Описатели объектов", call=full, expected=len(all_), actual=len(small))
    ca, cb = lab.view(a), lab.view(b)
    want = {p: [x, y] for p, x, y in gaps(ca.data, cb.data)}
    props = {k for x in (a, b) if x in d.by for k in d.by[x].scalars()}
    # новые сведения карточек сравнение показывать не обязано, и стороны у них не сверяются: в каждом ответе может стоять своё
    asked = lambda p: (m := re.fullmatch(r"/(?:at|kind|title|branches/\d+(?:/at|/count)?|props/(\w+))", str(p))) and m[1] in {None, "kind", *props}  # noqa: E731
    seen = [x.get("path") for x in all_]
    bad = off(filter(asked, want), [str(p) for p in seen if asked(p) or not str(p).startswith("/")])
    bad += "".join(f"\n{x['path']}: {x.get('left')!r} и {x.get('right')!r}, в карточках {want[x['path']]}" for x in all_ if x.get("path") in want and asked(x["path"]) and not agree(plain("changes", [x.get("left"), x.get("right")]), want[x["path"]]))
    lab.add("diff.props", "Сравнение называет все различия карточек и обе стороны", ca.ok and cb.ok and full.ok and not bad, tool="diff", param="right", cause="diff-wrong", table="Описатели объектов", call=full, expected=f"{len(want)} различий", actual=bad)
