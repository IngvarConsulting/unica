"""Проверка самих проверок: на заведомо испорченных данных они обязаны падать."""

from __future__ import annotations

import copy
import re

from . import finds, reads, report, writes
from .bench import Bench, delta
from .integrity import problems
from .lab import Lab
from .server import REFERENCE
from .truth import Dump, methods


def run(lab: Lab) -> None:
    files = {"src/" + p.relative_to(REFERENCE / "main").as_posix(): p.read_bytes() for p in (REFERENCE / "main").rglob("*") if p.is_file()}
    lab.add("scanner.clean", "Эталон цельный", not (p := problems(files)), tool="apply", area="source", cause="scanner", expected="нарушений нет", actual="\n".join(sorted(p)[:8]))
    doc, form = "src/Documents/ЗаказПокупателя.xml", "src/Documents/ЗаказПокупателя/Forms/ФормаДокумента/Ext/Form.xml"
    for n, (title, path, old, new) in enumerate([
            ("удалённый справочник", "src/Catalogs/Склады.xml", None, None), ("переименованный реквизит", doc, "<Name>Контрагент</Name>", "<Name>Клиент</Name>"), ("пропавшая команда формы", form, '<Command name="Заполнить"', '<Command name="Иная"'),
            ("битый XML", doc, "</Document>", "</Документ>"), ("повтор имени", doc, "<Name>Склад</Name>", "<Name>Контрагент</Name>"), ("объект вне состава", "src/Configuration.xml", "<Catalog>Склады</Catalog>", "")], 1):
        bad = dict(files)
        if old is None:
            del bad[path]
        else:
            assert old.encode() in bad[path], title
            bad[path] = bad[path].replace(old.encode(), new.encode(), 1)
        lab.add(f"scanner.integrity.{n}", f"Проверка целостности замечает: {title}", bool(problems(bad)), tool="apply", area="source", cause="scanner", expected="нарушение найдено")
    a, b = files[doc], re.sub(rb"<NumberLength>\d+", b"<NumberLength>77", files[doc], count=1)
    lab.add("scanner.delta", "Сравнение XML видит одно изменённое свойство", len(delta(a, b)) == 1, tool="apply", area="source", cause="scanner", expected=1, actual=len(delta(a, b)))
    lab.add("scanner.bsl", "Разбор модуля не путает строки и комментарии с методами", [m["name"] for m in methods('// Процедура А()\nФункция Б(В = "Процедура Г()") Экспорт\nКонецФункции\n')] == ["Б"], tool="view", area="source", cause="scanner", expected=["Б"])


DAMAGE = [   # файл, было, стало, проверки, которые обязаны упасть
    ("Catalogs/Склады.xml", "<CodeLength>9<", "<CodeLength>8<", ["node.Catalog.Склады.props"]),
    ("Configuration.xml", "<Catalog>Договоры</Catalog>", "", ["list.Catalog", "node.Catalog.Договоры", "node.Configuration"]),
    ("Documents/ЗаказПокупателя.xml", "<Name>Контрагент</Name>", "<Name>Клиент</Name>", ["part.Document.ЗаказПокупателя.Attribute"]),
    ("Constants/ОсновнойСклад.xml", "cfg:CatalogRef.Склады", "cfg:CatalogRef.Договоры", ["search.refs.Catalog.Склады.Constant.ОсновнойСклад"]),
    ("Catalogs/Контрагенты.xml", "cfg:CatalogRef.Договоры", "cfg:CatalogRef.Номенклатура", ["part.Catalog.Контрагенты.Attribute.ОсновнойДоговор.type"]),
    ("CommonModules/Цены/Ext/Module.bsl", "Пересчитать", "Перечислить", ["module.CommonModules/Цены/Ext/Module.methods"]),
    ("DataProcessors/ЗагрузкаЦен/Forms/ФормаСобытий/Ext/Form.xml", ">ФайлОчистка<", ">ФайлОткрытие<", ["module.DataProcessors/ЗагрузкаЦен/Forms/ФормаСобытий/Ext/Form/Module.facts"]),
    ("CommonModules/Запуск/Ext/Module.bsl", "Процедура ", "\r\nПроцедура ", ["module.CommonModules/Запуск/Ext/Module.facts", "module.CommonModules/Запуск/Ext/Module.body"]),
]


def damage(lab: Lab, b: Bench, d: Dump) -> None:
    """Сервер читает испорченную выгрузку, а сверяется всё с исправной: проверки чтения обязаны это заметить."""
    clean = {c["id"]: c["status"] for c in lab.checks}
    for path, old, new, _ in DAMAGE:
        f = b.ws / "src" / path
        t = f.read_bytes().decode("utf-8")
        assert old in t, (path, old)
        f.write_bytes(t.replace(old, new, 1).encode())
    small, touched, named = copy.copy(d), {p for p, *_ in DAMAGE}, {i for *_, ids in DAMAGE for i in ids}
    small.objects = [o for o in d.objects if o.file in touched or f"node.{o.kind}.{o.name}" in named or o.file.removesuffix(".xml") in {t.split("/Ext/")[0] for t in touched}]
    other = Lab([])    # свои записи: на карту они не попадают
    other.s = b.server
    for f in (reads.objects, reads.modules, finds.references):
        other.safe(f.__name__, f, other, small)
    lab.count += other.count
    b.back()
    seen, cut = {c["id"]: c["status"] for c in other.checks}, report.halted({"checks": other.checks})
    for i in (i for *_, ids in DAMAGE for i in ids if clean.get(i) in ("pass", None)):    # упавшая и без порчи ничего не докажет; проверки, которой нет, - ошибка списка
        fell = seen.get(i) == "fail"
        lab.add(f"scanner.damage.{i}", f"На испорченной выгрузке падает: {i}", None if cut and not fell else fell, tool="view", area="source", cause="no-answer" if cut and not fell else "scanner", expected="fail", actual=str(seen.get(i)))
    sabotage(lab, b)


def sabotage(lab: Lab, b: Bench) -> None:
    """Сценарий записи с неверным ожиданием обязан упасть."""
    other = Lab([])
    good = next(x for x in writes.SCEN if x.op == "attribute.add" and not x.refuse)
    writes.scenario(other, b, "wrong", "main", "src/", good._replace(has=["нет такого текста"], undo=[]))
    b.back()
    writes.scenario(other, b, "allowed", "main", "src/", good._replace(refuse="нет такой причины"))
    b.back()
    seen, cut = {c["id"]: c["status"] for c in other.checks}, report.halted({"checks": other.checks})
    for i, title in (("wrong.xml", "результата нет в файлах"), ("allowed", "недопустимая запись принята")):
        fell = seen.get(i) == "fail"
        lab.add(f"scanner.damage.{i}", f"Проверка записи замечает: {title}", None if cut and not fell else fell, tool="apply", area="source", cause="no-answer" if cut and not fell else "scanner", expected="fail", actual=str(seen))


def uncovered(lab: Lab) -> None:
    """Каждый параметр: его действие видно в файлах после записи либо отмечено, что проверки нет."""
    have = {(c["tool"], c["param"]) for c in lab.checks if c["status"] == "pass"}
    skipped = {(c["tool"], c["param"]) for c in lab.checks}
    for unit, u in lab.schema.items():
        for p in u["fields"]:
            if (unit, p) in have or u["group"] not in ("tools", "ops", "form", "run"):
                continue
            title, cid = f"{unit}: {p}", f"param.{unit.replace(' ', '.')}.{p}"
            if (unit, p) in lab.effects:
                lab.add(cid, f"{title} - значение видно в файлах", True, tool=unit, param=p, area="param", cause="param-no-effect", expected="значение из вызова")
            elif (unit, p) not in skipped:
                why, text = ("refused", "операция с ним отказала и назвала место") if (unit, p) in lab.refused else ("no-check", "параметр есть в контракте, его действие не сверено")
                lab.add(cid, title, None, tool=unit, param=p, area="param", cause=why, expected="отдельная проверка", actual=text)
