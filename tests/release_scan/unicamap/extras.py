"""Остальное: замечает ли check подсаженные дефекты, видны ли правки мимо unica, протокол, подсказанные вызовы, справка, задачи, словарь run."""

from __future__ import annotations

import json
import re
import shutil
from concurrent.futures import ThreadPoolExecutor
from typing import Any, Callable, NamedTuple

from .bench import Bench, Pool, lost
from .lab import Lab, plain, time_left
from .server import halted, working
from .truth import Dump
from .units import params_of


class D(NamedTuple):
    id: str
    title: str
    file: str
    old: str        # регулярное выражение
    new: str | None  # None - удалить файл
    at: str         # что проверяем
    say: str = ""   # что должно быть в диагностике
    root: str = "src/"


ORDER = "Documents/ЗаказПокупателя"
DEFECTS = [
    D("type", "Реквизит с типом несуществующего справочника", "Catalogs/Договоры.xml", r"<v8:Type>xs:decimal</v8:Type>\s*<v8:NumberQualifiers>.*?</v8:NumberQualifiers>", "<v8:Type>cfg:CatalogRef.НетТакого</v8:Type>", "Catalog.Договоры", "НетТакого"),
    D("default-form", "Основная форма объекта не существует", f"{ORDER}.xml", r"Document\.ЗаказПокупателя\.Form\.ФормаСписка<", "Document.ЗаказПокупателя.Form.НетФормы<", "Document.ЗаказПокупателя", "НетФормы"),
    D("handler", "Подписка вызывает несуществующий метод", "EventSubscriptions/ПередЗаписьюЗаказа.xml", r"РаботаСЗаказами\.ПередЗаписьюЗаказа<", "РаботаСЗаказами.НетМетода<", "EventSubscription.ПередЗаписьюЗаказа", "НетМетода"),
    D("job", "Регламентное задание вызывает несуществующий метод", "ScheduledJobs/ЗагрузкаКурсов.xml", r"ОбщегоНазначения\.\w+<", "ОбщегоНазначения.НетМетода<", "ScheduledJob.ЗагрузкаКурсов", "НетМетода"),
    D("form-path", "Путь данных формы ведёт к несуществующему реквизиту", f"{ORDER}/Forms/ФормаДокумента/Ext/Form.xml", r"<DataPath>Объект\.Контрагент</DataPath>", "<DataPath>Объект.НетРеквизита</DataPath>", "Document.ЗаказПокупателя.Form.ФормаДокумента", "НетРеквизита"),
    D("form-event", "Обработчика события формы нет в модуле", f"{ORDER}/Forms/ФормаДокумента/Ext/Form.xml", r'(<Event name="OnOpen"[^>]*>)\w+<', r"\1НетОбработчика<", "Document.ЗаказПокупателя.Form.ФормаДокумента", "НетОбработчика"),
    D("form-command", "Кнопка вызывает несуществующую команду", f"{ORDER}/Forms/ФормаДокумента/Ext/Form.xml", r"Form\.Command\.Заполнить<", "Form.Command.НетКоманды<", "Document.ЗаказПокупателя.Form.ФормаДокумента", "НетКоманды"),
    D("twins", "Два реквизита с одним именем", "Catalogs/Номенклатура.xml", r"<Name>Артикул</Name>", "<Name>ВидЦены</Name>", "Catalog.Номенклатура", "ВидЦены"),
    D("twins-case", "Имена реквизитов различаются только регистром", "Catalogs/Номенклатура.xml", r"<Name>Артикул</Name>", "<Name>видцены</Name>", "Catalog.Номенклатура", "(?i)видцены"),
    D("standard-name", "Реквизит назван как стандартный", "Catalogs/Номенклатура.xml", r"<Name>Артикул</Name>", "<Name>Наименование</Name>", "Catalog.Номенклатура", "Наименование"),
    D("uuid", "Два реквизита с одним uuid", f"{ORDER}.xml", r'(<Attribute uuid=")([^"]+)(">.*?<Attribute uuid=")[^"]+', r"\1\2\3\2", "Document.ЗаказПокупателя", "."),
    D("right", "Право на несуществующий объект", "Roles/Менеджер/Ext/Rights.xml", r"Document\.ЗаказПокупателя<", "Document.НетДокумента<", "Role.Менеджер", "НетДокумента"),
    D("subsystem", "В подсистеме несуществующий объект", "Subsystems/Склад.xml", r"Catalog\.Склады<", "Catalog.НетТакого<", "Subsystem.Склад", "НетТакого"),
    D("dcs-source", "Набор СКД ссылается на несуществующий источник", "Reports/АнализПродаж/Templates/ОсновнаяСхема/Ext/Template.xml", r"<dataSource>ИсточникДанных1</dataSource>", "<dataSource>НетИсточника</dataSource>", "Report.АнализПродаж.Template.ОсновнаяСхема", "НетИсточника"),
    D("xml", "Описатель - битый XML", "Catalogs/Договоры.xml", r"</Catalog>", "</Каталог>", "Catalog.Договоры", "Договоры|Каталог"),
    D("bsl", "Синтаксическая ошибка в модуле", "CommonModules/Цены/Ext/Module.bsl", r"КонецФункции(?!.*КонецФункции)", "", "CommonModule.Цены", r"(?i)(line|строк\w*|bsl)\W{0,4}(1[6-9]|20)\b"),    # место: от заголовка метода без конца до следующего метода
    D("option", "Функциональная опция хранится в несуществующей константе", "FunctionalOptions/ВестиСклады.xml", r"(<Location>)[^<]+<", r"\1Constant.НетКонстанты<", "FunctionalOption.ВестиСклады", "НетКонстанты"),
    D("fill", "Значение заполнения - несуществующее значение перечисления", "Catalogs/ВсеТипы.xml", r"EnumValue\.Розничная<", "EnumValue.НетЗначения<", "Catalog.ВсеТипы", "НетЗначения"),
    D("criterion", "Критерий отбора смотрит на несуществующий реквизит", "FilterCriteria/ПоКонтрагенту.xml", r"Attribute\.Контрагент<", "Attribute.НетРеквизита<", "FilterCriterion.ПоКонтрагенту", "НетРеквизита"),
    D("addressing", "Адресация задачи на несуществующее измерение", "Tasks/ЗадачаИсполнителя.xml", r"Dimension\.Номенклатура<", "Dimension.НетИзмерения<", "Task.ЗадачаИсполнителя", "НетИзмерения"),
    D("records", "Документ движет несуществующий регистр", f"{ORDER}.xml", r"AccumulationRegister\.ТоварыНаСкладах<", "AccumulationRegister.НетРегистра<", "Document.ЗаказПокупателя", "НетРегистра"),
    D("based", "Ввод на основании несуществующего объекта", f"{ORDER}.xml", r"Catalog\.Договоры<", "Catalog.НетТакого<", "Document.ЗаказПокупателя", "НетТакого"),
    D("journal", "Журнал регистрирует несуществующий документ", "DocumentJournals/ЖурналПродаж.xml", r"Document\.ЗаказПокупателя<", "Document.НетДокумента<", "DocumentJournal.ЖурналПродаж", "НетДокумента"),
    D("missing", "Объект есть в составе, а файла нет", "Catalogs/Договоры.xml", "", None, "Configuration", "Договоры"),
    D("unlisted", "Объекта нет в составе конфигурации, а файл есть", "Configuration.xml", r"\s*<Catalog>Договоры</Catalog>", "", "Configuration", "Договоры"),
    D("borrowed", "Заимствованный объект не найден в основной конфигурации", "Documents/ЗаказПокупателя.xml", r"(<ExtendedConfigurationObject>)[^<]+", r"\g<1>11111111-2222-4333-8444-555555555555", "Document.ЗаказПокупателя", ".", "ext/"),
]


def defects(lab: Lab, pool: Pool) -> None:
    def one(d: D) -> None:
        with pool.take() as b:
            at = ("main:" if d.root == "src/" else "ext:") + d.at
            f = b.ws / d.root / d.file
            clean = lab.call("check", {"at": at}, b.server)
            was = {json.dumps(x.get("message"), ensure_ascii=False) for x in clean.data.get("diagnostics") or []}
            if d.new is None:
                f.unlink()
            else:
                t = f.read_bytes().decode("utf-8-sig")
                n = re.sub(d.old, d.new, t, count=1, flags=re.S)
                assert n != t, f"дефект {d.id} не подсажен"
                f.write_bytes(("\ufeff" + n).encode())
            c, got = lab.pages("check", {"at": at, "limit": 50}, "diagnostics", b.server)
            new = [x for x in got if json.dumps(x.get("message"), ensure_ascii=False) not in was]
            text = json.dumps(new, ensure_ascii=False) + (str(c.r.get("summary")) if not c.ok else "")
            named = bool((new or not c.ok and d.say != ".") and all(x.get("message") for x in got) and re.search(d.say, text))
            lab.add(f"defect.{d.id}", f"check замечает: {d.title}", named, tool="check", param="at", cause="check-misses", table="Валидаторы", call=c, expected=f"диагностика называет {d.say if d.say != '.' else 'дефект'}",
                    actual=f"status: {c.data.get('status')}, новых диагностик {len(new)}: {text[:500]}")
    with ThreadPoolExecutor(len(pool.all)) as ex:
        list(ex.map(lambda d: lab.safe(f"defect.{d.id}", one, d), DEFECTS))


def outside(lab: Lab, b: Bench) -> None:
    """Файлы меняются мимо unica: git pull, выгрузка из Конфигуратора, правка рукой."""
    def edit(path: str, old: str, new: str) -> None:
        f = b.ws / path
        t = f.read_bytes().decode("utf-8-sig")
        assert old in t, (path, old)
        f.write_bytes(("\ufeff" + t.replace(old, new, 1)).encode())

    def step(cid: str, title: str, act: Callable[[], None], tool: str, args: dict[str, Any], want: Callable[[Any], bool], say: str, table: str) -> None:
        lab.call(tool, args, b.server)
        act()
        c = lab.call(tool, args, b.server)
        lab.add(f"outside.{cid}", title, bool(want(c)), tool=tool, param="at" if "at" in args else "query", area="index", cause="stale", table=table, call=c, expected=say)
        b.back()
    step("synonym", "Синоним поправлен в файле - view показывает новый", lambda: edit("src/Catalogs/Склады.xml", "Склады</v8:content>", "Хранилища</v8:content>"), "view", {"at": "main:Catalog.Склады"}, lambda c: "Хранилища" in str(c.data), "Хранилища", "Описатели объектов")
    step("method", "Метод добавлен в модуль - он в списке", lambda: edit("src/CommonModules/Цены/Ext/Module.bsl", "#КонецОбласти", "Процедура Свежая() Экспорт\r\nКонецПроцедуры\r\n#КонецОбласти"), "view", {"at": "main:CommonModule.Цены.Method"}, lambda c: "Свежая" in str(c.data), "Свежая", "Модули BSL")
    step("text", "Текст изменён - поиск видит новое", lambda: edit("src/CommonModules/Цены/Ext/Module.bsl", "Курс", "НовыйКурсВалюты"), "search", {"query": "НовыйКурсВалюты"}, lambda c: len(c.data.get("matches") or []) == 1, "одно вхождение", "Модули BSL")
    step("name", "Объект удалён - поиск имён его не показывает", lambda: ((b.ws / "src/Catalogs/Договоры.xml").unlink(), edit("src/Configuration.xml", "<Catalog>Договоры</Catalog>", "")), "search", {"corpus": "names", "query": "Договоры", "match": "nameContains"}, lambda c: c.ok and "main:Catalog.Договоры" not in str(c.data), "справочника нет в ответе", "Имена и синонимы")
    step("refs", "Ссылка убрана - поиск ссылок её не показывает", lambda: edit("src/Constants/ОсновнойСклад.xml", "cfg:CatalogRef.Склады", "cfg:CatalogRef.Договоры"), "search", {"corpus": "references", "at": "main:Catalog.Склады"}, lambda c: c.ok and "Constant.ОсновнойСклад" not in str(c.data), "константы нет в ответе", "Ссылки")
    edit("src/Catalogs/Договоры.xml", "</Catalog>", "</Каталог>")
    c = lab.call("view", {"at": "main:Catalog"}, b.server)    # правило INV.SOURCE.LOGICAL-READER-PARITY: неполный список не выдают за полный
    good = lab.view("main:Catalog.Склады", b.server)
    lab.add("outside.broken", "Повреждённый описатель назван в отказе, соседний объект читается", not c.ok and "Договоры" in str(c.r.get("summary")) and bool(c.code) and good.ok, tool="view", param="at", cause="broken-hidden", table="Описатели объектов", call=c if c.ok or good.ok else good,
            expected="отказ на main:Catalog с именем файла Договоры, main:Catalog.Склады читается")
    b.back()
    for _ in range(2):    # план построен, а файл изменился до исполнения. Второй раз - если план пропал вместе с демоном
        b.back()
        c, token = b.plan(lab, "main:Catalog.Склады", {"op": "props.set", "args": {"values": {"CodeLength": 12}}})
        edit("src/Catalogs/Склады.xml", "<CodeLength>9<", "<CodeLength>8<")
        x = b.run(lab, token, again=False)
        if not lost(x) or not b.widowed():
            break
        lab.replanned += 1
    lab.add("outside.plan", "Файл изменён после плана - исполнение отказано", x.says("(?i)stale|changed|измен|Склады"), tool="props.set Catalog", area="write", sev="crit", cause="stale", call=x, expected="отказ: исходник изменился", table="Описатели объектов")
    b.back()
    c, token = b.plan(lab, "main:Catalog.Склады", {"op": "props.set", "args": {"values": {"CodeLength": 12}}})
    first = b.run(lab, token)
    x = b.run(lab, b.token, again=False)
    lab.add("outside.twice", "Повтор исполненного токена не выдан за новую запись", first.ok and (x.says("(?i)token|plan|repeat|already|токен|план") or x.ok and bool(AGAIN.search(json.dumps(x.r, ensure_ascii=False)))), tool="apply", param="executionToken", area="write", sev="minor", cause="token-repeat", call=x, expected="отказ либо признак повтора")
    b.back()


# В удачном ответе сказано о повторе: признак с таким именем не пуст и не ложен, так назван mode либо об этом есть слова
AGAIN = re.compile(r'''(?i)"\w*(replay|already|repeat)\w*": (?!false|null|0\b|""|\[\]|\{\})|"mode": "\w*(replay|already|repeat)|'''
                   r'''"(?=[^"]*(token|plan|applied|executed|published|used))[^"]*(replay|already|repeat)[^"]*"(?!:)''')
NEXT_TOOLS = ("view", "search", "check", "diff", "resolve", "docs")


def advice(lab: Lab, hints: list[tuple[str, dict, str]]) -> None:
    """Каждый подсказанный в next вызов должен работать как есть."""
    seen: dict[str, tuple[str, dict, str]] = {}
    for t, a, src in hints:
        if t in NEXT_TOOLS and "cursor" not in a and "executionToken" not in a:
            seen.setdefault(json.dumps([t, a], ensure_ascii=False, sort_keys=True), (t, a, src))
    bad, n = sorted({f"после {src}: подсказан инструмент {t!r}, которого нет" for t, _, src in hints if t not in lab.schema}), 0
    pick = list(seen.values())
    pick, cut = pick[::max(1, len(pick) // 160)], 0
    with ThreadPoolExecutor(6) as ex:
        for (t, a, src), c in zip(pick, ex.map(lambda h: lab.call(h[0], h[1]), pick)):
            n, cut = n + 1, cut + halted(c.r)
            if not c.ok and not halted(c.r):
                bad.append(f"после {src}: {t} {json.dumps(a, ensure_ascii=False)} → {c.r.get('summary')}")
    lab.add("next.keys", "Аргументы подсказки лежат в одном и том же поле", len(lab.next_keys) == 1, tool="apply", param="executionToken", area="contract", sev="minor", cause="next-keys", expected="одно имя поля", actual=json.dumps(lab.next_keys, ensure_ascii=False))
    lab.add("next.works", "Вызовы, подсказанные в next, выполняются", not bad and n > 0, tool="view", param="at", area="contract", cause="next-broken", expected=f"{n} подсказок работают", actual="\n".join(bad[:12]), cut=cut)


def tools(lab: Lab) -> None:
    r = lab.s.rpc("tools/list")
    rows = (r.get("result") or {}).get("tools") or []
    tools = {t["name"]: t for t in rows}
    for t in ("view", "apply", "resolve", "search", "check", "diff", "run", "docs", "dependencies.install", "task.get", "task.result", "task.cancel"):
        lab.add(f"tool.{t}", f"Инструмент unica.{t} опубликован", f"unica.{t}" in tools, tool=t, area="tool", sev="crit", cause="tool-lost", expected="есть в tools/list")
    lab.add("tool.twins", "Каждый инструмент опубликован один раз", bool(rows) and len(tools) == len(rows), tool="view", area="tool", cause="tool-lost", expected=len(rows), actual=len(tools))
    for name, t in tools.items():
        lab.schema[name.removeprefix("unica.")] = {"group": "tools", "fields": params_of(t.get("inputSchema")), "at": "", "about": t.get("description", ""), "required": (t.get("inputSchema") or {}).get("required") or []}


def protocol(lab: Lab) -> None:
    bad = lambda cid, title, tool, args, want, param=None, cause="refusal-vague", sev="major": (lambda c: lab.add(f"refuse.{cid}", title, not c.ok and c.r.get("_bad") and bool(re.search(want, str(c.r.get("summary")))) and bool(c.code), tool=tool, param=param, area="contract", sev=sev, cause=cause, call=c, expected=f"isError, код отказа и причина ({want})"))(lab.call(tool, args))  # noqa: E731
    bad("arg", "Неизвестный аргумент назван", "view", {"at": "main:Catalog", "лишний": 1}, "лишний", "at")
    bad("kind", "Неизвестный вид объекта назван", "view", {"at": "main:Справочникус.Склады"}, "Справочникус", "at")
    bad("name", "Нет такого объекта: назван", "view", {"at": "main:Catalog.НетТакого"}, "НетТакого", "at")
    bad("set", "Нет такого набора: назван", "view", {"at": "нет:Catalog.Склады"}, "нет", "at")
    bad("limit", "Предел страницы вне границ", "view", {"at": "main:Catalog", "limit": 500}, "limit|50", "limit")
    bad("both", "from вместе с offset", "view", {"at": "main:Catalog", "from": "С", "offset": 1}, "from|offset", "from")
    bad("cursor", "Чужой курсор", "view", {"at": "main:Catalog", "cursor": "неверный"}, "(?i)cursor|курсор", "cursor")
    bad("corpus", "Неизвестный corpus", "search", {"query": "x", "corpus": "нет"}, "(?i)corpus|нет", "corpus")
    bad("regex", "Негодное регулярное выражение", "search", {"query": "(", "regex": True}, "(?i)regex|выражен", "regex")
    bad("empty", "Пустой запрос", "search", {"query": ""}, "(?i)query|запрос", "query")
    bad("role", "Неизвестная роль", "search", {"query": "x", "role": "нет"}, "(?i)role|нет", "role")
    bad("op", "Неизвестная операция названа", "apply", {"at": "main:Catalog.Склады", "ops": [{"op": "нет.такой", "args": {}}]}, "нет.такой", "ops")
    bad("token", "Неизвестный токен исполнения", "apply", {"executionToken": "00000000-0000-4000-8000-000000000000"}, "(?i)token|plan|план", "executionToken")
    bad("ops-empty", "Пустой список операций", "apply", {"at": "main:Catalog.Склады", "ops": []}, "(?i)ops", "ops")
    bad("path", "Файл вне рабочей области", "resolve", {"path": "../../etc/passwd"}, ".", "path")
    bad("diff", "Сравнение разных видов", "diff", {"left": "main:Catalog.Склады", "right": "main:Document.Оплата"}, "(?i)kind|вид", "right")
    bad("task", "Неизвестное задание", "task.result", {"taskId": "00000000-0000-4000-8000-000000000000"}, "(?i)task", "taskId")
    bad("component", "Неизвестный компонент назван", "dependencies.install", {"components": ["неттакого"]}, "неттакого", "components", sev="minor")
    bad("docs", "Неизвестный источник справки", "docs", {"query": "x", "source": "нет"}, "нет", "source")
    bad("run", "Неизвестная операция запуска", "run", {"op": "нет"}, "нет", "op")
    d = lab.call("view", {"at": "main:Справочник.Склады"})
    lab.add("view.russian", "Русское имя вида в адресе", d.ok or "Catalog" in str(d.r), tool="view", param="at", sev="minor", area="contract", cause="refusal-vague", call=d, expected="узел либо подсказка Catalog")
    for off, want in ((3, 3), (0, 0)):
        c = lab.call("view", {"at": "main:Catalog", "offset": off, "limit": 2})
        full, items = lab.pages("view", {"at": "main:Catalog"})
        lab.add(f"view.offset.{off}", f"offset={off}: страница с нужного места", c.ok and plain("items", c.data["items"]) == plain("items", items[want:want + 2]) and c.data.get("offset") == off and c.data.get("total") == len(items), tool="view", param="offset", area="param", cause="paging", call=c, expected=[i["at"] for i in items][want:want + 2])
    c = lab.call("view", {"at": "main:Catalog", "from": "ск"})
    n = next((n for n, i in enumerate(items) if i.get("at") == "main:Catalog.Склады"), 0)
    lab.add("view.from", "from находит первое имя с этим началом", c.ok and n > 0 and plain("items", c.data.get("items")) == plain("items", items[n:]) and (c.data.get("offset"), c.data.get("total")) == (n, len(items)), tool="view", param="from", area="param", cause="paging", call=c, expected="main:Catalog.Склады первым")
    c = lab.call("view", {"at": "main:Catalog", "from": "яяя"})
    lab.add("view.from.none", "from без совпадений - пустая страница", c.ok and not c.data.get("items") and c.data.get("offset") == c.data.get("total") == len(items), tool="view", param="from", area="param", cause="paging", call=c, expected="offset = total")
    c, parts = lab.pages("view", {"at": "main:Catalog", "limit": 2})
    lab.add("view.cursor", "Список страницами по 2 равен списку целиком", c.ok and len(items) > 2 and plain("items", parts) == plain("items", items), tool="view", param="cursor", area="param", cause="paging", call=c, expected=[i.get("at") for i in items], actual=parts if c.ok else "")


def service(lab: Lab, b: Bench) -> None:
    """Справка, задачи, установка компонентов, словарь run и проверка внешнего расширения."""
    c = lab.call("docs", {"query": "UnusedParameters", "source": "diagnostic-rule"})
    lab.add("docs.rule", "Правило диагностики находится по коду", c.ok and "UnusedParameters" in str(c.data), tool="docs", param="source", cause="docs", table="Справка", call=c, expected="страница правила")
    doc = next((h.get("documentId") for s in c.data.get("sections") or [] for h in s.get("hits") or []), None)
    if doc:
        o = lab.call("docs", {"query": doc})
        lab.add("docs.open", "Документ открывается по documentId", o.ok and "Неиспользуемый параметр" in str(o.r), tool="docs", param="query", cause="docs", table="Справка", call=o, expected="текст страницы")
    c = lab.call("docs", {"query": "НетТакогоПравила", "source": "diagnostic-rule"})
    lab.add("docs.unknown", "Неизвестный код правила: сказано, что не найден", (c.ok or c.says("(?i)rule|diagnostic|правил")) and "НетТакогоПравила" not in str([h for s in c.data.get("sections") or [] for h in s.get("hits") or []]), tool="docs", param="query", cause="docs", table="Справка", call=c, expected="пустой ответ либо отказ")
    c = lab.call("dependencies.install", {"components": ["bsl-analyzer"]})
    lab.add("deps", "Установленный движок взят из кэша", c.ok and "bsl-analyzer" in str(c.data), tool="dependencies.install", param="components", cause="deps", table="Движки", call=c, expected="версия и путь")
    for _ in range(5):    # в фон уходит только работа, которая не уложилась в срок ответа
        r = lab.s.ask("dependencies.install", {"components": ["bsl-analyzer"]})
        if task := working(r):
            break
    if task:
        state = lambda x: (x.data.get("task") or {}).get("status")  # noqa: E731
        g = lab.call("task.get", {"taskId": task})
        lab.add("task.get", "Состояние задания по номеру", g.ok and (g.data.get("task") or {}).get("taskId") == task and state(g) in ("queued", "submitted", "working", "completed"), tool="task.get", param="taskId", cause="task", table="Задания", call=g, expected="то же задание и его состояние")
        e = lab.call("task.result", {"taskId": task, "waitMs": 3000})
        lab.add("task.result", "Итог задания по номеру", e.ok and [x.get("component") for x in e.data.get("components") or []] == ["bsl-analyzer"], tool="task.result", param="taskId", cause="task", table="Задания", call=e, expected="итог установки bsl-analyzer")
        x = lab.call("task.cancel", {"taskId": task})
        lab.add("task.cancel", "Отмена завершённого задания безвредна", state(x) == "completed" or not x.ok and bool(x.code), tool="task.cancel", param="taskId", cause="task", table="Задания", call=x, expected="состояние completed либо отказ с причиной")
    else:
        for t, what in (("get", "Состояние задания по номеру"), ("result", "Итог задания по номеру"), ("cancel", "Отмена завершённого задания безвредна")):
            missing, fine = lab.absent(r), bool(r.get("ok"))    # отказ - не «ответ пришёл сразу»
            lab.add(f"task.{t}", what, None if missing or fine else False, tool=f"task.{t}", param="taskId", cause="no-engine" if missing else "no-task" if fine else "task", table="Задания", expected="номер задания", actual=str(r.get("summary")))
    c = lab.call("run", {})
    rows = c.data.get("operations") or []
    ops = {o["op"]: o for o in rows}
    want = ["extension.check", "infobase.create", "push", "pull", "make", "launch", "test.yaxunit", "infobase.dump", "infobase.restore", "extensions.list", "download", "web.publish"]
    engine = lab.s.plugin.runner
    lab.add("run.list", "Словарь операций запуска", c.ok and set(want) <= set(ops) and len(ops) == len(rows) if engine else None, tool="run", param="op", table="Запуск 1С", call=c, expected=want, actual=sorted(o["op"] for o in rows), cause="run" if engine else "no-engine")
    for n, o in ops.items():
        takes = params_of(o.get("argsSchema"))
        lab.schema[f"run {n}"] = {"group": "run", "fields": takes, "at": "", "required": (o.get("argsSchema") or {}).get("required") or [], "about": o.get("description", "")}
        if o.get("execution") == "previewApply":
            p = lab.call("run", {"op": n, "args": {}, "dryRun": True}, b.server)
            why = str(p.r.get("summary")).replace(n, "")    # имя операции есть и в отказе без причины
            lab.add(f"run.{n}", f"{n}: без базы и платформы - план либо понятный отказ", p.ok or bool(p.code and re.search("|".join(["(?i)infobase|extension|platform", *map(re.escape, takes)]), why)), tool=f"run {n}", param=None, area="contract", cause="run", table="Запуск 1С", call=p, expected="план либо отказ с кодом, который называет параметр, базу, расширение или платформу")
    out = b.ws.parent / f"{b.ws.name}-cfe"
    shutil.rmtree(out, ignore_errors=True)
    shutil.copytree(b.ws / "ext", out)
    c = lab.call("run", {"op": "extension.check", "args": {"input": str(out), "base": "main:Configuration"}}, b.server)
    lab.add("run.extension.check.good", "extension.check: годное расширение проходит", c.ok and c.data.get("status") in ("passed", "compatible", "ok"), tool="run extension.check", param="input", cause="run", table="Запуск 1С", call=c, expected="status: passed")
    f = out / "Documents/ЗаказПокупателя.xml"
    f.write_bytes(re.sub(rb"(<ExtendedConfigurationObject>)[^<]+", rb"\g<1>11111111-2222-4333-8444-555555555555", f.read_bytes(), count=1))
    c = lab.call("run", {"op": "extension.check", "args": {"input": str(out), "base": "main:Configuration"}}, b.server)
    lab.add("run.extension.check.bad", "extension.check: чужой uuid замечен", c.says("(?i)incompatib|uuid|несовмест") or (c.data.get("status") or "ok") not in ("passed", "compatible", "ok"), tool="run extension.check", param="base", cause="run", table="Запуск 1С", call=c, expected="несовместимость названа")
    shutil.rmtree(out, ignore_errors=True)


GIT = {f"repository.{x}" for x in ("attributes", "config_dump_info", "discovery", "generated_paths", "ignore", "index", "index_eol", "lfs", "working_eol")}


def twin(x: dict[str, Any], before: list[dict[str, Any]]) -> bool:
    """Такая строка уже была: вторая отличается от неё только лишним полем. Лишнее место - набор, свойство, строка - это уже другая строка."""
    return any(all(x[k] == y[k] for k in x.keys() & y.keys()) and not {"sourceSet", "metadataPath", "field", "path", "line", "at"} & (x.keys() ^ y.keys()) for y in before)


def valid(lab: Lab, dumps: list[Dump]) -> None:
    """На исправной выгрузке валидаторы не находят ошибок."""
    def one(o: Any) -> None:
        c, got = lab.pages("check", {"at": o.address, "limit": 50}, "diagnostics")
        runs = [*(c.data.get("validators") or []), "bsl"]
        err = [x for n, x in enumerate(got) if x.get("severity") not in ("error", "warning", "info", "hint") or not x.get("message") or x["severity"] == "error" and x.get("validator") != "bsl" or x.get("validator") not in runs or x.get("metadataPath", o.address.split(":")[1]) != o.address.split(":")[1] or twin(x, got[:n])]
        if c.data.get("status") not in ("passed", "readable") and not any(x.get("severity") == "error" for x in got):
            err.append({"message": f"status {c.data.get('status')}, а ошибок нет"})
        lab.add(f"valid.{o.address.replace(':', '.')}", f"check: {o.address} исправен", c.ok and not err, tool="check", param="at", cause="check-false", table="Валидаторы", call=c, expected="ни одной ошибки описателя", actual="\n".join(str(x.get("message") or x) for x in err[:6]) if c.ok else "")
    with ThreadPoolExecutor(6) as ex:
        list(ex.map(lambda o: lab.safe(f"valid.{o.address}", one, o), [o for d in dumps for o in [d.conf, *d.objects]]))
    c = lab.call("check", {})
    rows = c.data.get("checks") or []    # рабочая область прогона - не репозиторий git, поэтому его проверки пройти не могут
    # новая проверка области или репозитория не ошибка, если она не провалена
    odd = [x for n, x in enumerate(rows) if twin(x, rows[:n]) or x.get("status") not in (("notRun", "failed", *(() if x.get("id") in GIT else ("passed",))) if x.get("scope") == "repository" else ("passed",)) or not x.get("id") or not x.get("scope") or x.get("sourceSet", "main") not in ("main", "ext")]
    ready = [c.data.get(k) for k in ("status", "ready", "discoveredReady", "repositoryReady", "readinessState")]
    notes = c.data.get("diagnostics") or []
    odd += [x for n, x in enumerate(notes) if twin(x, notes[:n]) or not x.get("message") or x.get("severity") not in ("error", "warning", "info", "hint") or x["severity"] == "error" and x.get("scope") != "repository"]
    odd += [{"diagnosticCount": c.data.get("diagnosticCount")}] if c.data.get("diagnosticCount") != len(notes) else []
    lab.add("valid.workspace", "check без адреса: рабочая область готова", c.ok and ready == ["passed", True, True, False, "complete"] and bool(rows) and not odd, tool="check", param=None, cause="check-false", table="Валидаторы", call=c, expected="ready: true, проверки рабочей области пройдены, проверки репозитория - нет", actual=f"{ready}, {odd}" if c.ok else "")


def processes(lab: Lab) -> None:
    """Как вели себя процессы. Аварийный выход повтором прогона не снимается."""
    say = lambda x: "\n".join(x)[:1500]  # noqa: E731
    slow = time_left() <= 0
    lab.add("server.alive", "Сервер, командная строка и демон отвечают до конца прогона", not lab.fallen and not slow, tool="view", area="contract", sev="crit", cause="server-down", expected="ни одного падения и зависания", actual=say(lab.fallen) or "время прогона вышло")
    lab.add("server.daemon", "Демон не падает", not lab.lost, tool="view", area="contract", sev="crit", cause="crash", crash=True, expected="один демон на весь сеанс либо выход с кодом 0", actual=say(lab.lost))
    lab.add("server.panic", "В журналах нет паники", not lab.panics, tool="view", area="contract", sev="crit", cause="crash", crash=True, expected="нет строк panicked at", actual=say(lab.panics))
    lab.add("server.exit", "Сервер выходит сам, когда закрыт его ввод", not lab.exits, tool="view", area="contract", cause="exit", crash=lab.crash, expected="код 0 за 15 с", actual=say(lab.exits))
    lab.add("server.stdout", "В stdout только JSON-RPC", not lab.junk, tool="view", area="contract", cause="stdout", expected="только сообщения протокола", actual=say(lab.junk))
