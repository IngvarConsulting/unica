"""Независимое чтение выгрузки: что в ней есть на самом деле. С этим сверяются ответы unica."""

from __future__ import annotations

import re
import xml.etree.ElementTree as ET
from pathlib import Path
from typing import Any, Iterator

from . import bsltext

MD, V8, XR = "{http://v8.1c.ru/8.3/MDClasses}", "{http://v8.1c.ru/8.1/data/core}", "{http://v8.1c.ru/8.3/xcf/readable}"
XSI = "{http://www.w3.org/2001/XMLSchema-instance}"
FOLDER = {"Subsystem": "Subsystems", "StyleItem": "StyleItems", "Style": "Styles", "CommonPicture": "CommonPictures", "SessionParameter": "SessionParameters", "Role": "Roles", "CommonTemplate": "CommonTemplates",
          "FilterCriterion": "FilterCriteria", "CommonModule": "CommonModules", "CommonAttribute": "CommonAttributes", "ExchangePlan": "ExchangePlans", "XDTOPackage": "XDTOPackages", "WebService": "WebServices",
          "HTTPService": "HTTPServices", "WSReference": "WSReferences", "EventSubscription": "EventSubscriptions", "ScheduledJob": "ScheduledJobs", "SettingsStorage": "SettingsStorages",
          "FunctionalOption": "FunctionalOptions", "FunctionalOptionsParameter": "FunctionalOptionsParameters", "DefinedType": "DefinedTypes", "CommonCommand": "CommonCommands", "CommandGroup": "CommandGroups",
          "Constant": "Constants", "CommonForm": "CommonForms", "Catalog": "Catalogs", "Document": "Documents", "DocumentNumerator": "DocumentNumerators", "Sequence": "Sequences", "DocumentJournal": "DocumentJournals",
          "Enum": "Enums", "Report": "Reports", "DataProcessor": "DataProcessors", "InformationRegister": "InformationRegisters", "AccumulationRegister": "AccumulationRegisters",
          "ChartOfCharacteristicTypes": "ChartsOfCharacteristicTypes", "ChartOfAccounts": "ChartsOfAccounts", "AccountingRegister": "AccountingRegisters", "ChartOfCalculationTypes": "ChartsOfCalculationTypes",
          "CalculationRegister": "CalculationRegisters", "BusinessProcess": "BusinessProcesses", "Task": "Tasks", "ExternalDataSource": "ExternalDataSources", "Language": "Languages", "Bot": "Bots",
          "IntegrationService": "IntegrationServices", "WebSocketClient": "WebSocketClients", "PaletteColor": "PaletteColors"}
RU = {"Subsystem": "Подсистемы", "StyleItem": "Элементы стиля", "Style": "Стили", "CommonPicture": "Общие картинки", "SessionParameter": "Параметры сеанса", "Role": "Роли", "CommonTemplate": "Общие макеты",
      "FilterCriterion": "Критерии отбора", "CommonModule": "Общие модули", "CommonAttribute": "Общие реквизиты", "ExchangePlan": "Планы обмена", "XDTOPackage": "XDTO-пакеты", "WebService": "Web-сервисы",
      "HTTPService": "HTTP-сервисы", "WSReference": "WS-ссылки", "EventSubscription": "Подписки на события", "ScheduledJob": "Регламентные задания", "SettingsStorage": "Хранилища настроек",
      "FunctionalOption": "Функциональные опции", "FunctionalOptionsParameter": "Параметры функциональных опций", "DefinedType": "Определяемые типы", "CommonCommand": "Общие команды", "CommandGroup": "Группы команд",
      "Constant": "Константы", "CommonForm": "Общие формы", "Catalog": "Справочники", "Document": "Документы", "DocumentNumerator": "Нумераторы", "Sequence": "Последовательности", "DocumentJournal": "Журналы документов",
      "Enum": "Перечисления", "Report": "Отчёты", "DataProcessor": "Обработки", "InformationRegister": "Регистры сведений", "AccumulationRegister": "Регистры накопления",
      "ChartOfCharacteristicTypes": "Планы видов характеристик", "ChartOfAccounts": "Планы счетов", "AccountingRegister": "Регистры бухгалтерии", "ChartOfCalculationTypes": "Планы видов расчёта",
      "CalculationRegister": "Регистры расчёта", "BusinessProcess": "Бизнес-процессы", "Task": "Задачи", "ExternalDataSource": "Внешние источники данных", "Language": "Языки", "Bot": "Боты",
      "IntegrationService": "Сервисы интеграции", "Configuration": "Конфигурация"}


def tag(e: ET.Element) -> str:
    return e.tag.rsplit("}", 1)[-1]


def nstr(e: ET.Element | None) -> str | None:
    """Многоязычная строка в записи НСтр: ru = 'Валюты'."""
    if e is None:
        return None
    parts = [(i.findtext(f"{V8}lang") or "", i.findtext(f"{V8}content") or "") for i in e.findall(f"{V8}item")]
    return "; ".join(f"{a} = '{b.replace(chr(39), chr(39) * 2)}'" for a, b in parts)


def scalar(e: ET.Element) -> Any:
    """Значение простого свойства; ... - свойство составное."""
    if e.get(f"{XSI}nil") == "true":
        return None
    if len(e):
        return nstr(e) if all(k.tag == f"{V8}item" for k in e) else ...
    t = (e.text or "").strip()
    return {"true": True, "false": False}.get(t, t)


def types(e: ET.Element | None) -> list[str]:
    """Состав типа: xs:string, cfg:CatalogRef.Склады, cfg:DefinedType.Владелец."""
    return [re.sub(r"^d\d+p\d+:", "cfg:", (k.text or "").strip()) for k in (e if e is not None else []) if tag(k) in ("Type", "TypeSet")]


def limits(e: ET.Element | None) -> list[tuple[str, str]]:
    """Уточнения типа: длина, точность, знак, части даты - каждое своим именем из XML."""
    return [(tag(x), (x.text or "").strip().lower()) for q in (e if e is not None else []) if tag(q).endswith("Qualifiers") for x in q]


def handlers(root: ET.Element, at: str) -> dict[str, list[tuple[str, str, str]]]:
    """Метод модуля формы → где он назначен в Form.xml: чьё событие, адрес формы, элемента или команды, имя события."""
    out: dict[str, list[tuple[str, str, str]]] = {}

    def go(e: ET.Element, up: str, whose: str) -> None:
        for k in e:
            if tag(k) == "Event":
                out.setdefault((k.text or "").strip().lower(), []).append((whose, f"{at}.Item.{up}" if up else at, k.get("name") or ""))
            elif tag(k) == "Action" and up:
                out.setdefault((k.text or "").strip().lower(), []).append(("command", f"{at}.Command.{up}", "Execute"))
            else:
                go(k, k.get("name") or up, whose if k.get("name") is None else "formTable" if tag(k) == "Table" else "item")
    go(root, "", "form")
    return out


class Node:
    """Объект или его часть: вид, имя, свойства, вложенные части."""

    def __init__(self, e: ET.Element, address: str, file: str):
        self.e, self.kind, self.address, self.file = e, tag(e), address, file
        self.props = e.find(f"{MD}Properties")
        self.name = (self.props.findtext(f"{MD}Name") or "") if self.props is not None else (e.text or "").strip()

    def prop(self, name: str) -> ET.Element | None:
        return self.props.find(f"{MD}{name}") if self.props is not None else None

    def scalars(self) -> dict[str, Any]:
        return {tag(p): v for p in (self.props if self.props is not None else []) if (v := scalar(p)) is not ...}

    def children(self) -> list["Node"]:
        k = self.e.find(f"{MD}ChildObjects")
        return [Node(c, "", self.file) for c in (k if k is not None else [])]


class Dump:
    def __init__(self, root: Path, name: str):
        self.root, self.name = root, name
        self.conf = Node(ET.parse(root / "Configuration.xml").getroot()[0], f"{name}:Configuration", "Configuration.xml")
        self.order = [(c.kind, c.name) for c in self.conf.children()]
        self.objects = [Node(ET.parse(root / f"{FOLDER[k]}/{n}.xml").getroot()[0], f"{name}:{k}.{n}", f"{FOLDER[k]}/{n}.xml") for k, n in self.order]
        self.by = {o.address: o for o in self.objects}

    def of(self, kind: str) -> list[Node]:
        return [o for o in self.objects if o.kind == kind]

    def modules(self) -> Iterator[tuple[str, str, str]]:
        """Адрес модуля, путь, текст."""
        back = {v: k for k, v in FOLDER.items()}
        for f in sorted(self.root.rglob("*.bsl"), key=Path.as_posix):
            p, stem = f.relative_to(self.root).parts, f.stem
            text = f.read_bytes().decode("utf-8-sig").replace("\r\n", "\n")
            role = {"Module": "Form" if "Forms" in p or p[0] == "CommonForms" else "", "CommandModule": "Command", "ObjectModule": "Object", "ManagerModule": "Manager", "RecordSetModule": "RecordSet", "ValueManagerModule": "ValueManager"}.get(stem, stem.removesuffix("Module"))
            if p[0] == "Ext":
                yield f"{self.name}:Module.{role}", f.relative_to(self.root).as_posix(), text
                continue
            at = f"{self.name}:{back[p[0]]}.{p[1]}"
            if "Forms" in p:
                at += f".Form.{p[p.index('Forms') + 1]}"
            if "Commands" in p:
                at += f".Command.{p[p.index('Commands') + 1]}"
            if p[0] != "CommonModules":
                at += f".Module.{role or back[p[0]]}"
            yield at, f.relative_to(self.root).as_posix(), text


def methods(text: str) -> list[dict[str, Any]]:
    return bsltext.methods(text)
