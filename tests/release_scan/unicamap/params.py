"""Параметры инструментов, которые не меняют файлов: предел и курсор страниц, пробный запуск, выбор базы и версии."""

from __future__ import annotations

from .bench import Bench
from .lab import Lab, plain


def paging(lab: Lab) -> None:
    whole, rows = lab.pages("search", {"query": "Возврат", "limit": 50}, "matches")
    c = lab.call("search", {"query": "Возврат", "limit": 1})
    lab.add("search.limit", "limit=1: одно вхождение и курсор дальше", c.ok and bool(rows) and plain("matches", c.data.get("matches")) == plain("matches", rows[:1]) and plain("totals", c.data.get("totals")) == plain("totals", whole.data.get("totals")) and bool(c.r.get("cursor")), tool="search", param="limit", area="param", cause="paging", call=c, expected="первое вхождение, полные totals и cursor")
    _, rows = lab.pages("diff", {"left": "main:Catalog.Контрагенты", "right": "main:Catalog.Склады", "limit": 50}, "changes")
    c = lab.call("diff", {"left": "main:Catalog.Контрагенты", "right": "main:Catalog.Склады", "limit": 2})
    lab.add("diff.limit", "limit=2: два различия и курсор дальше", c.ok and len(rows) > 2 and plain("changes", c.data.get("changes")) == plain("changes", rows[:2]) and c.data.get("equal") is False and bool(c.r.get("cursor")), tool="diff", param="limit", area="param", cause="paging", call=c, expected="первые два различия и cursor")


def service(lab: Lab, b: Bench) -> None:
    doc = b.ws / "src/Documents/ЗаказПокупателя.xml"    # две поломки сразу: диагностик больше одной, их видно по страницам
    text = doc.read_bytes()
    for old, new in (("AccumulationRegister.ТоварыНаСкладах<", "AccumulationRegister.НетРегистра<"), ("AccountingRegister.Хозрасчетный<", "AccountingRegister.НетТакого<")):
        assert old.encode() in text, old
        text = text.replace(old.encode(), new.encode(), 1)
    doc.write_bytes(text)
    at = {"at": "main:Document.ЗаказПокупателя"}
    c = lab.call("check", {**at, "limit": 1}, b.server)
    whole = lab.pages("check", {**at, "limit": 50}, "diagnostics", b.server)[1]
    parts = lab.pages("check", {**at, "limit": 1}, "diagnostics", b.server)[1]
    both = all(any(x in str(m.get("message")) for m in whole) for x in ("НетРегистра", "НетТакого"))    # иначе две диагностики могут быть об одной поломке
    lab.add("check.limit", "limit=1: одна диагностика на странице", both and plain("diagnostics", c.data.get("diagnostics")) == plain("diagnostics", whole[:1]), tool="check", param="limit", area="param", cause="paging", table="Валидаторы", call=c, expected="одна диагностика")
    lab.add("check.cursor", "Диагностики по одной равны всему списку", both and plain("diagnostics", parts) == plain("diagnostics", whole), tool="check", param="cursor", area="param", cause="paging", table="Валидаторы", call=c, expected=f"{len(whole)}, среди них обе поломки", actual=len(parts))
    b.back()
    c = lab.call("dependencies.install", {"components": ["bsl-analyzer"], "version": "9.9.9"})
    lab.add("deps.version", "version чужого компонента: названо, к чему она относится", not c.ok and "version" in str(c.r.get("summary")) and bool(c.code), tool="dependencies.install", param="version", area="param", cause="refusal-vague", table="Движки", call=c, expected="отказ называет version")
    c = lab.call("run", {"op": "extension.check", "args": {"нет": 1}}, b.server)
    lab.add("run.args", "run: в args не те поля, названы нужные", not c.ok and "args.input" in str(c.r.get("summary")) and bool(c.code), tool="run", param="args", area="param", cause="refusal-vague", table="Запуск 1С", call=c, expected="отказ называет args.input и args.base")
    if not lab.s.plugin.runner:
        for name, param in (("dryRun: только план, платформа не запускается", "dryRun"), ("Неизвестная база: отказ, а не проверка другой", "infobase")):
            lab.add(f"run.{param}", name, None, tool="run", param=param, area="param", cause="no-engine", table="Запуск 1С")
        return
    c = lab.call("run", {"op": "infobase.check", "args": {}, "dryRun": True}, b.server)
    lab.add("run.dryRun", "dryRun: только план, платформа не запускается", c.ok and c.data.get("dryRun") is True, tool="run", param="dryRun", area="param", cause="run", table="Запуск 1С", call=c, expected="dryRun: true в ответе")
    c = lab.call("run", {"op": "infobase.check", "args": {}, "dryRun": True, "infobase": "НетТакойБазы"}, b.server)
    lab.add("run.infobase", "Неизвестная база: отказ, а не проверка другой", not c.ok and "infobase" in str(c.r.get("summary")) and bool(c.code), tool="run", param="infobase", area="param", cause="refusal-vague", table="Запуск 1С", call=c, expected="отказ называет infobase")
