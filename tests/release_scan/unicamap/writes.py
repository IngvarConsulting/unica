"""Запись: по сценарию на каждую операцию apply. План ничего не пишет, исполнение меняет ровно то, что нужно, обратная операция возвращает файлы байт в байт."""

from __future__ import annotations

import base64
import re
from collections import Counter
from collections.abc import Iterable
from concurrent.futures import ThreadPoolExecutor
from typing import Any, NamedTuple

from .bench import Bench, Pool, facts
from .integrity import problems
from .lab import Lab, passed
from .sweep import contract, fields
from .truth import FOLDER
from .units import params_of

STR = {"variants": [{"kind": "string", "length": 50, "allowedLength": "variable"}]}
NUM = {"variants": [{"kind": "number", "digits": 15, "fraction": 2, "sign": "any"}]}
RU = "ru = 'Проверка'"
CAT, DOC, REP, FORM = "Catalog.Контрагенты", "Document.ЗаказПокупателя", "Report.АнализПродаж.Template.ОсновнаяСхема", "Document.ЗаказПокупателя.Form.ФормаДокумента"
EV = "DataProcessor.ЗагрузкаЦен.Form.ФормаСобытий"
UUID = "a1b2c3d4-1111-4111-8111-111111111111"
Op = tuple[str, str, dict[str, Any]]   # адрес, операция, аргументы


class S(NamedTuple):
    op: str
    title: str
    do: list[Op]
    has: list[str] = []            # что должно появиться в изменённых файлах (регулярные выражения)
    no: list[str] = []             # чего там быть не должно
    undo: list[Op] | None = None   # обратная операция: файлы байт в байт как были
    see: str = ""                  # адрес, который после записи должен читаться
    gone: str = ""                 # адрес, который после записи должен исчезнуть
    refuse: str = ""               # операция обязана отказать; в тексте отказа - это слово
    may: str = ""                  # отказать операция тоже вправе, если назовёт это место; предупреждение в плане снимает нарушения только в названных местах
    also: str = ""                 # что ещё в файлах операция меняет по праву
    told: list[str] = []           # все адреса в changed, когда по файлам их не вывести: операция трогает объект и его часть


def it(at: str, op: str, *items: dict) -> Op:
    return at, op, {"items": list(items)}


def va(at: str, op: str, **values: Any) -> Op:
    return at, op, {"values": values}


def rm(at: str, op: str) -> Op:
    return at, op, {}


SCEN: list[S] = [
    # реквизиты и состав
    S("attribute.add", "Реквизит справочника", [it(CAT, "attribute.add", {"name": "Адрес", "type": STR, "synonym": "ru = 'Адрес'"})], [r"<Name>Адрес</Name>"], undo=[rm(f"{CAT}.Attribute.Адрес", "attribute.remove")], see=f"{CAT}.Attribute.Адрес"),
    S("attribute.add", "Реквизит табличной части", [it(f"{DOC}.TabularSection.Товары", "attribute.add", {"name": "Сумма", "type": NUM})], [r"<Name>Сумма</Name>"], undo=[rm(f"{DOC}.TabularSection.Товары.Attribute.Сумма", "attribute.remove")], see=f"{DOC}.TabularSection.Товары.Attribute.Сумма"),
    S("attribute.add", "Реквизит регистра сведений", [it("InformationRegister.ЦеныНоменклатуры", "attribute.add", {"name": "Автор", "type": STR})], [r"<Name>Автор</Name>"], undo=[rm("InformationRegister.ЦеныНоменклатуры.Attribute.Автор", "attribute.remove")]),
    S("attribute.add", "Реквизит формы", [it(FORM, "attribute.add", {"name": "Итог", "type": "decimal(15,2)"})], [r'<Attribute name="Итог"'], undo=[rm(f"{FORM}.Attribute.Итог", "attribute.remove")], see=f"{FORM}.Attribute.Итог"),
    S("attribute.add", "Имя уже занято", [it(CAT, "attribute.add", {"name": "ИНН", "type": STR})], refuse="ИНН"),
    S("attribute.add", "Имя занято табличной частью", [it(CAT, "attribute.add", {"name": "КонтактнаяИнформация", "type": STR})], refuse="КонтактнаяИнформация"),
    S("attribute.add", "Имя занято в другом регистре букв", [it(CAT, "attribute.add", {"name": "инн", "type": STR})], refuse="(?i)инн"),
    S("attribute.add", "Имя стандартного реквизита", [it(CAT, "attribute.add", {"name": "Наименование", "type": STR})], refuse="Наименование"),
    S("attribute.add", "Тип - несуществующий справочник", [it(CAT, "attribute.add", {"name": "Ссылка1", "type": {"variants": [{"kind": "reference", "metadataPath": "Catalog.НетТакого"}]}})], refuse="НетТакого", may="НетТакого"),
    S("attribute.set", "Синоним, комментарий и обязательность", [va(f"{CAT}.Attribute.ИНН", "attribute.set", synonym=RU, comment="к", required=True)], [r"Проверка", r"<Comment>к</Comment>", r"<FillChecking>ShowError</FillChecking>"], undo=[va(f"{CAT}.Attribute.ИНН", "attribute.set", synonym="ru = 'ИНН'", comment="", required=False)]),
    S("attribute.set", "Переименование реквизита: ссылки на него", [va(f"{DOC}.Attribute.Контрагент", "attribute.set", newName="Клиент")], [r"<Name>Клиент</Name>"], may="ФормаДокумента|ПоКонтрагенту", undo=[va(f"{DOC}.Attribute.Клиент", "attribute.set", newName="Контрагент")]),
    S("attribute.set", "Смена типа на число", [va(f"{CAT}.Attribute.ИНН", "attribute.set", type=NUM, fillValue={"kind": "number", "value": "0"})], [r"<v8:Type>xs:decimal</v8:Type>"]),
    S("attribute.remove", "Реквизит без ссылок", [rm("Catalog.Номенклатура.Attribute.Артикул", "attribute.remove")], no=[r"<Name>Артикул</Name>"], gone="Catalog.Номенклатура.Attribute.Артикул"),
    S("attribute.remove", "Реквизит, на который ссылаются форма и критерий отбора", [rm(f"{DOC}.Attribute.Контрагент", "attribute.remove")], refuse="ФормаДокумента|ПоКонтрагенту", may="ФормаДокумента|ПоКонтрагенту"),
    S("attribute.copy", "Копия реквизита табличной части", [va(f"{CAT}.TabularSection.КонтактнаяИнформация.Attribute.Вид", "attribute.copy", name="ВидКопия")], [r"<Name>ВидКопия</Name>"], undo=[rm(f"{CAT}.TabularSection.КонтактнаяИнформация.Attribute.ВидКопия", "attribute.remove")]),
    S("tabularSection.add", "Табличная часть с реквизитами", [it(CAT, "tabularSection.add", {"name": "Счета", "synonym": RU, "attributes": [{"name": "Номер", "type": STR}]})], [r"<Name>Счета</Name>", r"<Name>Номер</Name>"], undo=[rm(f"{CAT}.TabularSection.Счета", "tabularSection.remove")], see=f"{CAT}.TabularSection.Счета"),
    S("tabularSection.set", "Переименование табличной части", [va(f"{DOC}.TabularSection.Товары", "tabularSection.set", newName="Строки")], [r"<Name>Строки</Name>"], may="ФормаДокумента", undo=[va(f"{DOC}.TabularSection.Строки", "tabularSection.set", newName="Товары")]),
    S("tabularSection.set", "Синоним табличной части", [va(f"{DOC}.TabularSection.Товары", "tabularSection.set", synonym=RU)], [r"Проверка"]),
    S("tabularSection.remove", "Табличная часть без ссылок", [rm(f"{CAT}.TabularSection.КонтактнаяИнформация", "tabularSection.remove")], no=[r"<Name>КонтактнаяИнформация</Name>"], gone=f"{CAT}.TabularSection.КонтактнаяИнформация"),
    S("tabularSection.remove", "Табличная часть, показанная на форме", [rm(f"{DOC}.TabularSection.Товары", "tabularSection.remove")], refuse="ФормаДокумента", may="ФормаДокумента"),
    S("dimension.add", "Измерение регистра сведений", [it("InformationRegister.ЦеныНоменклатуры", "dimension.add", {"name": "Регион", "type": STR, "master": True, "mainFilter": True})], [r"<Name>Регион</Name>", r"<Master>true</Master>"], undo=[rm("InformationRegister.ЦеныНоменклатуры.Dimension.Регион", "dimension.remove")], see="InformationRegister.ЦеныНоменклатуры.Dimension.Регион"),
    S("dimension.set", "Синоним измерения", [va("AccumulationRegister.ТоварыНаСкладах.Dimension.Склад", "dimension.set", synonym=RU)], [r"Проверка"], undo=[va("AccumulationRegister.ТоварыНаСкладах.Dimension.Склад", "dimension.set", synonym="ru = 'Склад'")]),
    S("dimension.set", "Переименование измерения с адресацией задачи", [va("InformationRegister.ЦеныНоменклатуры.Dimension.Номенклатура", "dimension.set", newName="Товар")], [r"<Name>Товар</Name>"], may="ЗадачаИсполнителя", undo=[va("InformationRegister.ЦеныНоменклатуры.Dimension.Товар", "dimension.set", newName="Номенклатура")]),
    S("dimension.remove", "Измерение без ссылок", [rm("InformationRegister.ЦеныНоменклатуры.Dimension.ВидЦены", "dimension.remove")], no=[r"<Name>ВидЦены</Name>"], gone="InformationRegister.ЦеныНоменклатуры.Dimension.ВидЦены"),
    S("dimension.remove", "Измерение, на которое ссылается адресация задачи", [rm("InformationRegister.ЦеныНоменклатуры.Dimension.Номенклатура", "dimension.remove")], refuse="ЗадачаИсполнителя", may="ЗадачаИсполнителя"),
    S("resource.add", "Ресурс регистра накопления", [it("AccumulationRegister.ТоварыНаСкладах", "resource.add", {"name": "Сумма", "type": NUM})], [r"<Name>Сумма</Name>"], undo=[rm("AccumulationRegister.ТоварыНаСкладах.Resource.Сумма", "resource.remove")], see="AccumulationRegister.ТоварыНаСкладах.Resource.Сумма"),
    S("resource.set", "Синоним ресурса", [va("InformationRegister.ЦеныНоменклатуры.Resource.Цена", "resource.set", synonym=RU)], [r"Проверка"]),
    S("resource.remove", "Добавленный ресурс удалён", [it("AccumulationRegister.ТоварыНаСкладах", "resource.add", {"name": "Сумма", "type": NUM}), rm("AccumulationRegister.ТоварыНаСкладах.Resource.Сумма", "resource.remove")], undo=[]),
    S("enumValue.add", "Значение перечисления после первого", [it("Enum.ВидыЦен", "enumValue.add", {"name": "Закупочная", "synonym": RU, "position": {"after": "Оптовая"}})], [r"<Name>Оптовая</Name>.*<Name>Закупочная</Name>.*<Name>Розничная</Name>"], undo=[rm("Enum.ВидыЦен.EnumValue.Закупочная", "enumValue.remove")], see="Enum.ВидыЦен.EnumValue.Закупочная"),
    S("enumValue.set", "Порядок значений", [va("Enum.ВидыЦен.EnumValue.Розничная", "enumValue.set", position={"before": "Оптовая"})], [r"<Name>Розничная</Name>.*<Name>Оптовая</Name>"], undo=[va("Enum.ВидыЦен.EnumValue.Розничная", "enumValue.set", position={"after": "Оптовая"})]),
    S("enumValue.set", "Переименование значения, указанного в значении заполнения", [va("Enum.ВидыЦен.EnumValue.Розничная", "enumValue.set", newName="Базовая")], [r"<Name>Базовая</Name>"], may="ВсеТипы"),
    S("enumValue.remove", "Значение без ссылок", [rm("Enum.ВидыЦен.EnumValue.Оптовая", "enumValue.remove")], no=[r"<Name>Оптовая</Name>"], gone="Enum.ВидыЦен.EnumValue.Оптовая"),
    S("enumValue.remove", "Значение, указанное в значении заполнения", [rm("Enum.ВидыЦен.EnumValue.Розничная", "enumValue.remove")], refuse="ВсеТипы", may="ВсеТипы"),
    S("column.add", "Графа журнала", [it("DocumentJournal.ЖурналПродаж", "column.add", {"name": "Автор"})], [r"<Name>Автор</Name>"], undo=[rm("DocumentJournal.ЖурналПродаж.Column.Автор", "column.remove")], see="DocumentJournal.ЖурналПродаж.Column.Автор"),
    S("column.set", "Синоним графы", [va("DocumentJournal.ЖурналПродаж.Column.Сумма", "column.set", synonym=RU)], [r"Проверка"]),
    S("column.remove", "Графа удалена", [rm("DocumentJournal.ЖурналПродаж.Column.Сумма", "column.remove")], no=[r"<Name>Сумма</Name>"], gone="DocumentJournal.ЖурналПродаж.Column.Сумма"),
    S("command.add", "Команда справочника", [it(CAT, "command.add", {"name": "Печать", "synonym": RU})], [r"<Name>Печать</Name>"], undo=[rm(f"{CAT}.Command.Печать", "command.remove")], see=f"{CAT}.Command.Печать"),
    S("command.add", "Команда формы", [it(FORM, "command.add", {"name": "Пересчитать"})], [r'<Command name="Пересчитать"'], see=f"{FORM}.Command.Пересчитать"),
    S("command.set", "Синоним команды", [va(f"{CAT}.Command.ОткрытьДосье", "command.set", synonym=RU)], [r"Проверка"]),
    S("command.set", "Переименование команды с модулем", [va(f"{CAT}.Command.ОткрытьДосье", "command.set", newName="Досье")], [r"<Name>Досье</Name>"], undo=[va(f"{CAT}.Command.Досье", "command.set", newName="ОткрытьДосье")], see=f"{CAT}.Command.Досье.Module.Command.Method",
      told=[CAT, f"{CAT}.Command.ОткрытьДосье.Module.Command", f"{CAT}.Command.Досье.Module.Command"]),
    S("command.remove", "Команда вместе с модулем", [rm(f"{CAT}.Command.ОткрытьДосье", "command.remove")], no=[r"<Name>ОткрытьДосье</Name>"], gone=f"{CAT}.Command.ОткрытьДосье", told=[CAT, f"{CAT}.Command.ОткрытьДосье.Module.Command"]),
    S("predefinedItem.add", "Предопределённый элемент", [it(CAT, "predefinedItem.add", {"id": UUID, "name": "Поставщик", "code": "000000009", "description": "Поставщик"})], [rf'id="{UUID}"', r"<Name>Поставщик</Name>"], undo=[rm(f"{CAT}.PredefinedItem.Поставщик", "predefinedItem.remove")], see=f"{CAT}.PredefinedItem.Поставщик"),
    S("predefinedItem.add", "Первый предопределённый у справочника без них", [it("Catalog.Склады", "predefinedItem.add", {"id": UUID, "name": "Основной", "description": "Основной склад"})], [r"<Name>Основной</Name>"], undo=[rm("Catalog.Склады.PredefinedItem.Основной", "predefinedItem.remove")], see="Catalog.Склады.PredefinedItem.Основной"),
    S("predefinedItem.set", "Наименование предопределённого", [va(f"{CAT}.PredefinedItem.Служебный", "predefinedItem.set", description="Другое")], [r"<Description>Другое</Description>"]),
    S("predefinedItem.remove", "Вложенный предопределённый", [rm(f"{CAT}.PredefinedItem.РозничныйПокупатель", "predefinedItem.remove")], no=[r"<Name>РозничныйПокупатель</Name>"], gone=f"{CAT}.PredefinedItem.РозничныйПокупатель"),
    # объекты
    *(S("object.create", f"Новый объект: {k}", [va("Configuration", "object.create", **{"kind": k, "name": "НовыйОбъект", **more})], [rf"<{k}>НовыйОбъект</{k}>"], undo=[rm(f"{k}.НовыйОбъект", "object.remove")], see=f"{k}.НовыйОбъект", may=r"Document\." if "Register" in k else "")
      for k, more in [(k, {}) for k in ("Catalog", "Document", "Enum", "Constant", "CalculationRegister", "ChartOfAccounts", "ChartOfCharacteristicTypes",
                                        "ChartOfCalculationTypes", "BusinessProcess", "Task", "ExchangePlan", "DocumentJournal", "Report", "DataProcessor", "CommonModule", "ScheduledJob", "EventSubscription", "HTTPService",
                                        "DefinedType", "CommandGroup", "Language", "StyleItem", "Style", "CommonPicture", "SessionParameter", "CommonTemplate", "CommonAttribute", "WSReference", "WebSocketClient", "SettingsStorage",
                                        "FunctionalOption", "FunctionalOptionsParameter", "Bot", "PaletteColor", "CommonCommand", "CommonForm", "DocumentNumerator", "Sequence", "ExternalDataSource", "IntegrationService")]
      + [("FilterCriterion", {"type": {"variants": [{"kind": "reference", "metadataPath": "Catalog.Склады"}]}}), ("XDTOPackage", {"namespace": "http://example.org/new"})]),
    *(S("object.create", f"Новый объект: {k} с составом", [va("Configuration", "object.create", kind=k, name="НовыйОбъект"), *more], [rf"<{k}>НовыйОбъект</{k}>"], undo=[rm(f"{k}.НовыйОбъект", "object.remove")], see=f"{k}.НовыйОбъект.Resource.Сумма", may=r"Document\.") for k, more in (
        ("InformationRegister", [it("InformationRegister.НовыйОбъект", "dimension.add", {"name": "Объект", "type": STR}), it("InformationRegister.НовыйОбъект", "resource.add", {"name": "Сумма", "type": NUM})]),
        ("AccumulationRegister", [it("AccumulationRegister.НовыйОбъект", "dimension.add", {"name": "Объект", "type": STR}), it("AccumulationRegister.НовыйОбъект", "resource.add", {"name": "Сумма", "type": NUM})]),
        ("AccountingRegister", [it("AccountingRegister.НовыйОбъект", "resource.add", {"name": "Сумма", "type": NUM})]))),
    S("object.create", "Имя уже занято", [va("Configuration", "object.create", kind="Catalog", name="Склады")], refuse="Склады"),
    S("object.create", "Имя занято в другом регистре букв", [va("Configuration", "object.create", kind="Catalog", name="склады")], refuse="(?i)склады"),
    S("object.copy", "Копия справочника с формами", [va("Catalog", "object.copy", **{"from": "main:Catalog.Контрагенты", "name": "Партнеры"})], [r"<Catalog>Партнеры</Catalog>", r"CatalogObject\.Партнеры"], no=[], undo=[rm("Catalog.Партнеры", "object.remove")], see="Catalog.Партнеры.Attribute.ИНН"),
    S("object.copy", "Копия документа с формами", [va("Document", "object.copy", **{"from": "main:Document.ЗаказПокупателя", "name": "ЗаказКопия"})], [r"<Document>ЗаказКопия</Document>"], undo=[rm("Document.ЗаказКопия", "object.remove")], see="Document.ЗаказКопия.Form.ФормаДокумента"),
    S("object.remove", "Справочник, на который ссылаются", [rm("Catalog.Склады", "object.remove")], refuse="ТоварыНаСкладах|ВсеТипы|ОсновнойСклад|ЗаказПокупателя|Партии"),
    S("object.remove", "Объект без ссылок", [rm("DataProcessor.ЗагрузкаЦен", "object.remove")], no=[r"<DataProcessor>ЗагрузкаЦен</DataProcessor>"], gone="DataProcessor.ЗагрузкаЦен"),
    S("object.remove", "Общий модуль, который вызывают", [rm("CommonModule.Цены", "object.remove")], refuse="ОчисткаВерсий|Запуск"),
    S("subsystem.create", "Подсистема", [va("Configuration", "subsystem.create", name="Финансы")], [r"<Subsystem>Финансы</Subsystem>"], undo=[rm("Subsystem.Финансы", "object.remove")], see="Subsystem.Финансы"),
    S("childSubsystem.add", "Вложенная подсистема", [it("Subsystem.Склад", "childSubsystem.add", {"name": "Остатки"})], [r"<Name>Остатки</Name>"], undo=[rm("Subsystem.Склад.Subsystem.Остатки", "childSubsystem.remove")], see="Subsystem.Склад.Subsystem.Остатки"),
    S("childSubsystem.remove", "Вложенная подсистема со своей вложенной", [rm("Subsystem.Продажи.Subsystem.Розница", "childSubsystem.remove")], gone="Subsystem.Продажи.Subsystem.Розница"),
    S("content.add", "Объект в подсистеме", [it("Subsystem.Склад", "content.add", {"object": "Catalog.Договоры"})], [r"Catalog\.Договоры"], undo=[it("Subsystem.Склад", "content.remove", {"object": "Catalog.Договоры"})]),
    S("content.remove", "Объект убран из подсистемы", [it("Subsystem.Склад", "content.remove", {"object": "Catalog.Склады"})], no=[r"Catalog\.Склады"]),
    S("content.set", "Авторегистрация плана обмена", [it("ExchangePlan.Филиалы", "content.set", {"at": "main:Catalog.Склады", "autoRecord": "Allow"})], [r"Catalog\.Склады"]),
    S("subsystemOrder.set", "Порядок подсистем", [va("Configuration", "subsystemOrder.set", subsystems=["Subsystem.Склад", "Subsystem.Продажи", "Subsystem.Администрирование"])], [r"Subsystem\.Склад.*Subsystem\.Продажи"], told=["Configuration"]),
    S("role.create", "Роль", [va("Configuration", "role.create", name="Кладовщик")], [r"<Role>Кладовщик</Role>"], undo=[rm("Role.Кладовщик", "object.remove")], see="Role.Кладовщик"),
    S("right.add", "Права на справочник", [it("Role.Менеджер", "right.add", {"object": "Catalog.Контрагенты", "rights": {"Read": True, "View": True}})], [r"<name>Catalog\.Контрагенты</name>"], see="Role.Менеджер.Right.Catalog_Контрагенты"),
    S("right.set", "Одно право", [va("Role.Менеджер.Right.Document_ЗаказПокупателя", "right.set", right="View", value=True)], [r"<name>View</name>"], undo=[va("Role.Менеджер.Right.Document_ЗаказПокупателя", "right.set", right="View", value=False)]),
    S("right.set", "Ограничение записей", [va("Role.Менеджер.Right.Document_ЗаказПокупателя", "right.set", right="Read", rls="ГДЕ Срочный = ИСТИНА")], [r"ГДЕ Срочный = ИСТИНА"]),
    S("relation.add", "Ввод на основании", [va("Document.Оплата", "relation.add", relation="basedOn", targets=[{"metadataPath": "Document.ЗаказПокупателя"}])], [r"<BasedOn>.*Document\.ЗаказПокупателя"], undo=[va("Document.Оплата", "relation.remove", relation="basedOn", targets=[{"metadataPath": "Document.ЗаказПокупателя"}])]),
    S("relation.remove", "Ввод на основании убран", [va(DOC, "relation.remove", relation="basedOn", targets=[{"metadataPath": "Catalog.Договоры"}])], no=[r"<BasedOn>.*Catalog\.Договоры"]),
    S("relation.replace", "Ввод на основании заменён целиком", [va(DOC, "relation.replace", relation="basedOn", targets=[{"metadataPath": "Document.Оплата"}])], [r"<BasedOn>.*Document\.Оплата"], no=[r"<BasedOn>(?:(?!</BasedOn>).)*Catalog\.Договоры"]),
    S("supportRule.set", "Правило поддержки без файла поставки", [va(CAT, "supportRule.set", rule="editable")], refuse=r"(?i)\bsupport\b|поддержк|ParentConfigurations"),
    S("supportCapability.set", "Возможность изменения без поддержки", [va("Configuration", "supportCapability.set", enabled=True)], refuse=r"(?i)\bsupport\b|поддержк|ParentConfigurations"),
    S("panels.set", "Панели приложения", [va("Configuration", "panels.set", top=["open"], left=["sections"])], [r"."], told=["Configuration"]),
    S("homePage.set", "Начальная страница", [va("Configuration", "homePage.set", template="OneColumn", left=[{"form": "main:CommonForm.ФормаВопроса"}])], [r"ФормаВопроса"], told=["Configuration"]),
    S("help.create", "Справка объекта, у которого есть модули", [va(CAT, "help.create", lang="ru")], [r"<Page>ru</Page>"]),
    S("help.create", "Справка объекта без папки Ext", [va("Catalog.Склады", "help.create", lang="ru")], [r"<Page>ru</Page>"]),
    # формы
    S("form.add", "Форма элемента", [it("Catalog.Склады", "form.add", {"name": "ФормаЭлемента", "type": "ObjectForm"})], [r"<Form>ФормаЭлемента</Form>"], undo=[rm("Catalog.Склады.Form.ФормаЭлемента", "form.remove")], also="/DefaultObjectForm ", see="Catalog.Склады.Form.ФормаЭлемента"),
    S("form.add", "Форма списка", [it("Catalog.Склады", "form.add", {"name": "ФормаСписка", "type": "ListForm"})], [r"<Form>ФормаСписка</Form>", r"DynamicList"], undo=[rm("Catalog.Склады.Form.ФормаСписка", "form.remove")], also="/DefaultListForm "),
    S("form.set", "Основная форма объекта", [va(CAT, "form.set", defaultChoiceForm="ФормаВыбора")], [r"<DefaultChoiceForm>Catalog\.Контрагенты\.Form\.ФормаВыбора</DefaultChoiceForm>"]),
    S("form.remove", "Форма, назначенная основной", [rm(f"{CAT}.Form.ФормаЭлемента", "form.remove")], no=[r"<Form>ФормаЭлемента</Form>", r"<DefaultObjectForm>Catalog"], gone=f"{CAT}.Form.ФормаЭлемента"),
    S("props.set", "Свойство формы", [va(FORM, "props.set", AutoTitle=True, Width=60)], [r"<Width>60</Width>"]),
    S("item.add", "Поле ввода в группе", [it(f"{FORM}.Item.ГруппаШапка", "item.add", {"name": "Склад", "type": "InputField", "path": "Объект.Склад"})], [r'<InputField name="Склад"', r"<DataPath>Объект\.Склад</DataPath>"], undo=[rm(f"{FORM}.Item.Склад", "item.remove")], see=f"{FORM}.Item.Склад"),
    S("item.add", "Кнопка команды формы", [it(FORM, "item.add", {"name": "КнопкаЗаполнить", "type": "Button", "command": "Заполнить"})], [r'<Button name="КнопкаЗаполнить"', r"Form\.Command\.Заполнить"], undo=[rm(f"{FORM}.Item.КнопкаЗаполнить", "item.remove")]),
    S("item.add", "Группа, страницы и таблица", [it(FORM, "item.add", {"name": "Подвал", "type": "UsualGroup"}, {"name": "Закладки", "type": "Pages"}, {"name": "ТаблицаПодбор", "type": "Table", "path": "Подбор"})], [r'<UsualGroup name="Подвал"', r'<Pages name="Закладки"', r'<Table name="ТаблицаПодбор"']),
    S("item.add", "Путь к несуществующему реквизиту", [it(FORM, "item.add", {"name": "Поле1", "type": "InputField", "path": "Объект.НетТакого"})], refuse="НетТакого", may="НетТакого"),
    S("item.add", "Имя элемента занято", [it(FORM, "item.add", {"name": "Контрагент", "type": "InputField", "path": "Объект.Склад"})], refuse="Контрагент"),
    S("item.move", "Перенос поля в группу и обратно", [va(f"{FORM}.Item.Надпись", "item.move", into="ГруппаШапка")], [r"."]),
    S("item.remove", "Таблица с вложенными элементами", [rm(f"{FORM}.Item.Товары", "item.remove")], no=[r'<Table name="Товары"', r'name="ТоварыНоменклатура"'], gone=f"{FORM}.Item.Товары"),
    S("event.bind", "Обработчик события формы", [va(f"{FORM}.Event.OnClose", "event.bind", handler="ПриЗакрытии")], [r'<Event name="OnClose"[^>]*>ПриЗакрытии</Event>']),
    S("event.implement", "Обработчик события документа", [rm("Document.Черновик.Module.Object.Event.BeforeWrite", "event.implement")], [r"Процедура ПередЗаписью\(Отказ"]),
    S("event.implement", "Обработчик события элемента формы", [rm(f"{FORM}.Item.Срочный.Event.OnChange", "event.implement")], [r"Процедура СрочныйПриИзменении\(Элемент\)", r'<Event name="OnChange"[^>]*>СрочныйПриИзменении</Event>'], told=[FORM, f"{FORM}.Module.Form"]),
    # код
    S("code.insert", "Метод в конец модуля", [("CommonModule.Цены", "code.insert", {"text": "Процедура Новая() Экспорт\nКонецПроцедуры\n"})], [r"Процедура Новая\(\) Экспорт\r?\nКонецПроцедуры"], see="CommonModule.Цены.Method.Новая"),
    S("code.insert", "Метод после другого метода", [("CommonModule.Цены.Method.Курс", "code.insert", {"text": "Процедура Новая() Экспорт\nКонецПроцедуры\n", "position": "after"})], [r"Функция Курс.*КонецФункции.*Процедура Новая"], see="CommonModule.Цены.Method.Новая"),
    S("code.replace", "Замена фрагмента", [("CommonModule.ОбщегоНазначения", "code.replace", {"text": "Окр(Значение, 3)", "selector": {"anchor": "Окр(Значение, 2)"}})], [r"Окр\(Значение, 3\)"], undo=[("CommonModule.ОбщегоНазначения", "code.replace", {"text": "Окр(Значение, 2)", "selector": {"anchor": "Окр(Значение, 3)"}})]),
    S("code.replace", "Тело метода целиком", [("CommonModule.Цены.Method.Курс.Body", "code.replace", {"text": "Функция Курс(Знач Валюта) Экспорт\n\tВозврат 7;\nКонецФункции\n"})], [r"Возврат 7;"]),
    S("code.replace", "Незакрытая процедура", [("CommonModule.Цены.Method.Курс.Body", "code.replace", {"text": "Функция Курс(Знач Валюта) Экспорт\n\tВозврат 7;\n"})], refuse="(?i)syntax|pars|синтакс|токен"),
    # макеты и СКД
    *(S("template.add", f"Макет: {t}", [it(CAT, "template.add", {"name": "Новый", "templateType": t})], [r"<Template>Новый</Template>"], undo=[rm(f"{CAT}.Template.Новый", "template.remove")], see=f"{CAT}.Template.Новый") for t in ("SpreadsheetDocument", "DataCompositionSchema")),
    S("template.set", "Синоним макета", [va(f"{CAT}.Template.Карточка", "template.set", synonym=RU)], [r"Проверка"]),
    S("template.remove", "Макет", [rm(f"{CAT}.Template.Карточка", "template.remove")], no=[r"<Template>Карточка</Template>"], gone=f"{CAT}.Template.Карточка"),
    S("template.remove", "Основная схема отчёта", [rm(REP, "template.remove")], no=[r"<MainDataCompositionSchema>Report"]),
    S("dataSource.add", "Источник данных", [it(REP, "dataSource.add", {"name": "Внешний"})], [r"<name[^>]*>Внешний</name>"], undo=[rm(f"{REP}.DataSource.Внешний", "dataSource.remove")], see=f"{REP}.DataSource.Внешний"),
    S("dataSource.set", "Вид источника", [va(f"{REP}.DataSource.ИсточникДанных1", "dataSource.set", kind="External")], [r"<dataSourceType[^>]*>External</dataSourceType>"]),
    S("dataSource.remove", "Источник, который использует набор", [rm(f"{REP}.DataSource.ИсточникДанных1", "dataSource.remove")], refuse="(?i)dataset|Продажи|набор"),
    S("dataSet.add", "Набор-запрос", [it(REP, "dataSet.add", {"name": "Остатки", "kind": "Query", "dataSource": "ИсточникДанных1", "query": "ВЫБРАТЬ 1 КАК Сумма"})], [r"<name[^>]*>Остатки</name>", r"ВЫБРАТЬ 1 КАК Сумма"], undo=[rm(f"{REP}.DataSet.Остатки", "dataSet.remove")], see=f"{REP}.DataSet.Остатки"),
    S("dataSet.set", "Автозаполнение полей", [va(f"{REP}.DataSet.Продажи", "dataSet.set", autoFillFields=False)], [r"<autoFillFields[^>]*>false</autoFillFields>"]),
    S("dataSet.remove", "Набор", [rm(f"{REP}.DataSet.Продажи", "dataSet.remove")], no=[r"<name[^>]*>Продажи</name>"], gone=f"{REP}.DataSet.Продажи"),
    S("query.set", "Текст запроса", [va(f"{REP}.DataSet.Продажи.Query", "query.set", query="ВЫБРАТЬ 5 КАК Номенклатура")], [r"ВЫБРАТЬ 5 КАК Номенклатура"]),
    S("query.patch", "Замена в запросе", [va(f"{REP}.DataSet.Продажи.Query", "query.patch", find="Т.Ссылка", replace="Т.Родитель", once=True)], [r"Т\.Родитель"], undo=[va(f"{REP}.DataSet.Продажи.Query", "query.patch", find="Т.Родитель", replace="Т.Ссылка", once=True)]),
    S("field.add", "Поле набора", [it(f"{REP}.DataSet.Продажи", "field.add", {"field": "Склад", "dataPath": "Склад"})], [r"<dataPath[^>]*>Склад</dataPath>"], undo=[rm(f"{REP}.DataSet.Продажи.Field.Склад", "field.remove")]),
    S("field.set", "Заголовок поля", [va(f"{REP}.DataSet.Продажи.Field.Номенклатура", "field.set", title=RU)], [r"Проверка"]),
    S("field.remove", "Поле набора", [rm(f"{REP}.DataSet.Продажи.Field.Номенклатура", "field.remove")], no=[r"<dataPath[^>]*>Номенклатура</dataPath>"]),
    S("fieldRole.set", "Роль поля", [va(f"{REP}.DataSet.Продажи.Field.Номенклатура", "fieldRole.set", role={"dimension": True})], [r"<[\w:]*dimension[^>]*>true</"]),
    S("parameter.add", "Параметр схемы", [it(REP, "parameter.add", {"name": "Организация", "type": "string", "title": RU})], [r"<name[^>]*>Организация</name>"], undo=[rm(f"{REP}.Parameter.Организация", "parameter.remove")], see=f"{REP}.Parameter.Организация"),
    S("parameter.set", "Заголовок параметра", [va(f"{REP}.Parameter.Период", "parameter.set", title=RU)], [r"Проверка"]),
    S("parameter.rename", "Имя параметра", [va(f"{REP}.Parameter.Период", "parameter.rename", newName="ПериодОтчета")], [r"<name[^>]*>ПериодОтчета</name>"], undo=[va(f"{REP}.Parameter.ПериодОтчета", "parameter.rename", newName="Период")]),
    S("parameter.reorder", "Порядок параметров", [it(REP, "parameter.add", {"name": "Второй", "type": "string"}), it(REP, "parameter.reorder", {"name": "Второй"}, {"name": "Период"})], [r"<name[^>]*>Второй</name>.*<name[^>]*>Период</name>"]),
    S("parameter.remove", "Параметр", [rm(f"{REP}.Parameter.Период", "parameter.remove")], no=[r"<name[^>]*>Период</name>"]),
    S("calculatedField.add", "Вычисляемое поле", [it(REP, "calculatedField.add", {"name": "Двойное", "expression": "2 * 2"})], [r"<expression[^>]*>2 \* 2</expression>"]),
    S("total.add", "Итог", [it(REP, "total.add", {"field": "Номенклатура", "expression": "Количество(Номенклатура)"})], [r"Количество\(Номенклатура\)"]),
    S("variant.add", "Вариант настроек", [it(REP, "variant.add", {"name": "Дополнительный", "title": RU})], [r"Дополнительный"]),
    S("dataSetLink.add", "Связь наборов", [it(REP, "dataSet.add", {"name": "Остатки", "kind": "Query", "dataSource": "ИсточникДанных1", "query": "ВЫБРАТЬ 1 КАК Номенклатура"}), it(REP, "dataSetLink.add", {"source": "Продажи", "destination": "Остатки", "sourceExpression": "Номенклатура", "destinationExpression": "Номенклатура"})], [r"<dataSetLink[^>]*>.*<sourceDataSet[^>]*>Продажи"]),
    # XDTO и внешние источники
    S("objectType.add", "Тип объекта XDTO", [va("XDTOPackage.ФорматОбмена", "objectType.add", name="Клиент")], [r'<objectType name="Клиент"'], undo=[rm("XDTOPackage.ФорматОбмена.Type.Клиент", "type.remove")], see="XDTOPackage.ФорматОбмена.Type.Клиент"),
    S("valueType.add", "Тип значения XDTO", [va("XDTOPackage.ФорматОбмена", "valueType.add", name="Код", base="xs:string", facets={"maxLength": 9})], [r'<valueType name="Код"', r"9"], undo=[rm("XDTOPackage.ФорматОбмена.Type.Код", "type.remove")]),
    S("property.add", "Свойство типа XDTO", [va("XDTOPackage.ФорматОбмена.Type.Заказ", "property.add", property={"name": "Дата", "type": "xs:date", "lowerBound": 0})], [r'name="Дата"'], undo=[rm("XDTOPackage.ФорматОбмена.Type.Заказ.Property.Дата", "property.remove")], see="XDTOPackage.ФорматОбмена.Type.Заказ.Property.Дата"),
    S("property.rename", "Имя свойства XDTO", [va("XDTOPackage.ФорматОбмена.Type.Заказ.Property.Номер", "property.rename", newName="Код")], [r'name="Код"'], undo=[va("XDTOPackage.ФорматОбмена.Type.Заказ.Property.Код", "property.rename", newName="Номер")]),
    S("property.remove", "Свойство XDTO", [rm("XDTOPackage.ФорматОбмена.Type.Заказ.Property.Номер", "property.remove")], no=[r'name="Номер"']),
    S("type.remove", "Тип XDTO", [rm("XDTOPackage.ФорматОбмена.Type.ВидДокумента", "type.remove")], no=[r'name="ВидДокумента"']),
    S("table.add", "Таблица внешнего источника", [it("ExternalDataSource.СтараяБаза", "table.add", {"name": "Заказы", "tableType": "Table", "nameInDataSource": "orders"})], [r"Заказы"], see="ExternalDataSource.СтараяБаза.Table.Заказы"),
    S("field.add", "Поле таблицы внешнего источника", [it("ExternalDataSource.СтараяБаза.Table.Клиенты", "field.add", {"name": "Телефон", "type": STR, "nameInDataSource": "phone"})], [r"<Name>Телефон</Name>"]),
    S("cube.add", "Куб внешнего источника", [it("ExternalDataSource.СтараяБаза", "cube.add", {"name": "Продажи", "nameInDataSource": "sales"})], [r"Продажи"], see="ExternalDataSource.СтараяБаза.Cube.Продажи"),
    S("function.add", "Функция внешнего источника", [it("ExternalDataSource.СтараяБаза", "function.add", {"name": "Итог", "returnValue": True, "type": NUM, "expressionInDataSource": "dbo.Total(&1)"})], [r"Итог"]),
]
EXT: list[S] = [
    S("object.borrow", "Заимствование справочника", [("Configuration", "object.borrow", {"from": "main:Catalog.Склады"})], [r"<Catalog>Склады</Catalog>", r"<ObjectBelonging>Adopted</ObjectBelonging>"], see="Catalog.Склады", told=["Configuration", "Catalog.Склады"]),
    S("object.borrow", "Заимствование формы", [("Configuration", "object.borrow", {"from": f"main:{CAT}.Form.ФормаЭлемента"})], [r"<Form>ФормаЭлемента</Form>", r"BaseForm"], see=f"{CAT}.Form.ФормаЭлемента", told=["Configuration", CAT, f"{CAT}.Form.ФормаЭлемента"]),
    S("object.create", "Собственный справочник расширения", [va("Configuration", "object.create", kind="Catalog", name="др_Настройки")], [r"<Catalog>др_Настройки</Catalog>"], undo=[rm("Catalog.др_Настройки", "object.remove")], see="Catalog.др_Настройки"),
    S("attribute.add", "Реквизит заимствованного документа", [it(DOC, "attribute.add", {"name": "др_Источник", "type": STR})], [r"<Name>др_Источник</Name>"], undo=[rm(f"{DOC}.Attribute.др_Источник", "attribute.remove")]),
    S("code.insert", "Метод в модуль расширения", [("CommonModule.др_Цены", "code.insert", {"text": "Процедура др_Новая() Экспорт\nКонецПроцедуры\n"})], [r"Процедура др_Новая"]),
]


def qualify(set_: str, at: str) -> str:
    return f"{set_}:{at}"


def run(lab: Lab, pool: Pool) -> None:
    ids: dict[str, int] = {}
    jobs = []
    for set_, root, table in (("main", "src/", SCEN), ("ext", "ext/", EXT)):
        for s in table:
            key = f"write.{s.op}" + ("" if set_ == "main" else ".ext")
            ids[key] = ids.get(key, 0) + 1
            jobs.append((f"{key}.{ids[key]}", set_, root, s))
            unit = lab.schema.setdefault(s.op, {"group": "ops", "fields": {}, "at": ""}) if s.op != "props.set" else None
            if unit is not None and not unit["at"]:
                unit["at"] = qualify(set_, s.do[-1][0])

    def contracts(op: str) -> None:
        u = lab.schema[op]
        c = contract(lab, u["at"], op)
        u["fields"] = fields(c) or fields(c, "items") or {k: v for k, v in params_of(c.get("argsSchema")).items() if k not in ("at",)}
        u["about"] = c.get("effect", "")
    with ThreadPoolExecutor(len(pool.all)) as ex:
        list(ex.map(lambda op: lab.safe(f"contract.{op}", contracts, op), dict.fromkeys(j[3].op for j in jobs if j[3].op != "props.set")))

        def one(j: tuple) -> None:
            with pool.take() as b:
                scenario(lab, b, *j)
        list(ex.map(lambda j: lab.safe(j[0], one, j), jobs))


def warnings(r: Any, on: bool = False) -> str:
    """Предупреждения удачного ответа одной строкой."""
    if isinstance(r, dict):
        return " ".join(warnings(v, on or k in ("warnings", "limits", "diagnostics")) for k, v in r.items())
    return " ".join(warnings(v, on) for v in r) if isinstance(r, list) else str(r) if on else ""


def scenario(lab: Lab, b: Bench, cid: str, set_: str, root: str, s: S) -> None:
    title, base = f"{s.op}: {s.title}", problems(b.was, root)
    kw: dict[str, Any] = {"tool": s.op, "area": "write"}
    ops = [{"op": o, "args": a} for _, o, a in s.do]
    at = qualify(set_, s.do[0][0])
    for (t, _, _), o in list(zip(s.do, ops))[1:]:
        o["args"] = {**o["args"], "at": qualify(set_, t)}
    c, token = b.plan(lab, at, ops, keep=cid)
    text = str(c.r.get("summary")) + str(c.r.get("diagnostics"))
    if s.may and not s.refuse and not token and re.search(s.may, text):
        lab.add(cid, f"{title} - отказ называет место", True, cause="op-refused", call=c, expected=f"план с executionToken или отказ, который называет место ({s.may})", **kw)
        with lab.lock:
            lab.refused |= {(op, p) for _, op, a in s.do for p, _ in passed(a)}
        for x in ("plan", "diff", "exec", "told", "xml", "only", "whole", "check", "view", "undo"):
            lab.add(f"{cid}.{x}", title, None, cause="refused", expected="операция исполнена", actual="операция отказала и назвала место", **kw)
        return
    said = set(re.findall(s.may, warnings(c.r))) if s.may and c.ok and s.op != "object.create" else set()    # места, названные в предупреждении. Новый объект чужих ссылок не рвёт: у него may - только для отказа

    def broken(now: dict[str, bytes | None]) -> tuple[set[str], list[str]]:
        """Новые нарушения: все и те, о месте которых план не предупредил."""
        new = problems({p: d for p, d in {**b.was, **now}.items() if d is not None}, root) - base
        return new, sorted(x for x in new if not any(w in x for w in said))
    if s.refuse:
        if c.ok and token:
            b.run(lab, token)
            new, hidden = broken(current(b))
            lab.add(cid, title, bool(said) and not hidden, cause="write-not-refused", sev="crit" if new else "major", call=c, expected=f"отказ, который называет причину ({s.refuse})", actual="записано. " + "\n".join(hidden[:6]), **kw)
        else:
            lab.add(cid, title, bool(said) or c.says(s.refuse), cause="refusal-vague", call=c, expected=f"отказ называет причину ({s.refuse})", **kw)
        return
    if not lab.add(cid, f"{title} - план принят", c.ok and bool(token), sev="crit", cause="op-refused", call=c, expected="план с executionToken", **kw):
        return
    lab.add(f"{cid}.plan", f"{title} - план ничего не пишет", current(b) == {}, sev="crit", cause="plan-writes", call=c, expected="файлы не тронуты", actual=str(sorted(current(b))[:5]), **kw)
    d, chunks = b.diff(lab, token)
    shown = b.token    # план мог смениться уже здесь
    x = b.run(lab, shown)
    if not lab.add(f"{cid}.exec", f"{title} - исполнено", x.ok, sev="crit", cause="exec-refused", call=x, expected="ok: true", **kw):
        return
    now = current(b)
    rest = torn(chunks, {p[len(root):]: b.was.get(p) for p in now}, {p[len(root):]: v for p, v in now.items()})
    files = {p[len(root):] for p in b.was.keys() | now.keys() if p.startswith(root)}    # что было до записи или появилось после неё
    other = bool(rest) and b.token != shown    # демон ушёл между diff и исполнением: исполнен новый план, а у новых узлов каждый раз новые uuid
    lab.add(f"{cid}.diff", f"{title} - diff плана верен: те же файлы и те же строки", None if other else d.ok and not rest, tool="diff", param="executionToken", area="answer", cause="no-answer" if other else "diff-incomplete", call=d, expected=sorted(p[len(root):] for p in now), actual="\n".join(rest[:12]) if d.ok else "")
    both = touched(s.do, {p: b.was.get(p) for p in now}, now)
    told, quiet, alien = named([str(z.get("at", "")) for z in x.r.get("changed") or []], set_, {p[len(root):] for p in now}, files, both, s.told)
    lab.add(f"{cid}.told", f"{title} - changed называет каждый изменённый объект", not quiet and not alien, cause="changed-incomplete", call=x, expected=sorted(now), actual=f"changed: {told}; молча изменены: {quiet}" + (f"; чужие или повторные: {alien}" if alien else ""), **kw)
    text = "\n".join((v or b"").decode("utf-8", "replace") for v in now.values())
    bad = [f"нет: {p}" for p in s.has if not re.search(p, text, re.S)] + [f"осталось: {p}" for p in s.no if re.search(p, text, re.S)]
    lab.add(f"{cid}.xml", f"{title} - результат в файлах", not bad and bool(now or s.undo == []), sev="crit", cause="write-wrong", call=x, expected=s.has + [f"без {n}" for n in s.no], actual="\n".join(bad) + f"\nизменены: {sorted(now)}", **kw)
    source = {(a.get("values") or {}).get("from", "").partition(":")[2] for _, _, a in s.do} - {""}    # у копии состав тот же, что у образца
    origin = "\n".join(v.decode("utf-8", "replace") for p, v in b.was.items() if v and p.startswith(root) and p.endswith(".xml") and owner(p[len(root):]) in source)
    extra = stray(s, {p: b.was.get(p) for p in now}, now, origin)
    lab.add(f"{cid}.only", f"{title} - соседнее в файлах прежнее, лишнего нет", not extra, sev="crit", cause="stray-change", call=x, expected="соседнее прежнее, новые части названы в операции", actual="в операции не названо: " + "\n".join(extra[:8]), **kw)
    if not bad:
        added = "\n".join("\n".join(set((v or b"").decode("utf-8", "replace").split("\n")) - set((b.was.get(p) or b"").decode("utf-8", "replace").split("\n"))) for p, v in now.items()) + "\n".join(now)
        with lab.lock:
            lab.effects |= {("apply", "at"), ("apply", "ops")} | {(op, p) for _, op, a in s.do for p, v in passed(a) if visible(p, v, added)}
    new, hidden = broken(now)
    lab.add(f"{cid}.whole", f"{title} - выгрузка осталась цельной", not hidden, sev="crit", cause="integrity", call=x, expected="ни одной новой висячей ссылки либо предупреждение о каждой в плане", actual="\n".join(hidden[:8]), **kw)
    if new:
        ch = lab.call("check", {"at": at}, b.server)
        lab.add(f"{cid}.check", f"check замечает последствие: {s.title}", ch.data.get("status") != "passed", tool="check", param="at", area="answer", cause="check-misses", call=ch, expected="нарушение названо", actual=str(ch.data.get("status")))
    for a, want in ((s.see, True), (s.gone, False)):
        if a:
            v = lab.view(qualify(set_, a), b.server)
            lab.add(f"{cid}.view", f"{title} - " + ("новый узел читается" if want else "удалённого узла больше нет"), v.ok if want else v.says(f"(?i)not.?found|{a.split('.')[-1]}"), cause="write-not-seen", call=v, expected="ok: true" if want else "not_found", **{**kw, "area": "answer"})
    if s.undo:
        ops = [{"op": o, "args": {**a, "at": qualify(set_, t)}} for t, o, a in s.undo]
        u, token = b.plan(lab, qualify(set_, s.undo[0][0]), ops)
        y = b.run(lab, token) if token else u
        left = current(b)
        lab.add(f"{cid}.undo", f"{title} - обратная операция вернула файлы байт в байт", y.ok and not left, sev="major" if not y.ok else "minor", cause="undo-refused" if not y.ok else "undo-leftovers", call=u, expected="файлы как до правки", actual="" if not y.ok else "отличаются: " + first(b, left), **kw)


# где в файле параметр операции назван иначе
XML = {"required": "FillChecking", "kind": "dataSourceType", "rls": "restrictionByCondition"}


def parts(lines: Counter[str]) -> Counter[str]:
    """Сколько раз записана каждая часть с именем: «файл:/путь/Тег[Имя]». Строка состава, как <Form>Имя</Form>, - тоже часть."""
    out: Counter[str] = Counter()
    for x, n in lines.items():
        at, _, value = x.partition(" = ")
        if re.search(r"/ChildObjects/\w+$", at) and (name := value.partition("|")[0]):
            at += f"[{name}]"
        if at.endswith("]") and (value == "|" or ".bsl:" not in at):    # в модуле под именем метода записаны и все его строки
            out[at] += n
    return out


def stray(s: S, was: dict[str, bytes | None], now: dict[str, bytes | None], origin: str = "") -> list[str]:
    """Что в файлах пропало, изменилось или появилось сверх названного в операциях. Сравнивается всё, что было до записи,
    и каждая новая часть с именем: реквизит, форма, элемент, метод. origin - описание объекта, с которого снята копия."""
    old, new = (sum((facts(p, d) for p, d in files.items()), Counter()) for files in (was, now))
    said = [s.also] if s.also else []

    def words(v: Any) -> list[str]:
        return [x for y in (v.values() if isinstance(v, dict) else v) for x in words(y)] if isinstance(v, (dict, list)) else [v] if isinstance(v, str) and len(v) > 2 else []
    for at, op, args in s.do:
        (noun, verb), p = op.split("."), at.split(".")
        if verb not in ("set", "rename", "replace", "patch", "remove", "move"):    # остальные только добавляют
            continue
        name = re.escape(p[-2 if len(p) % 2 else -1]) if len(p) > 1 else r"\w+"
        if fresh := (args.get("values") or {}).get("newName"):    # переименование: смотрим, что осталось под прежним именем
            back: Counter[str] = Counter()
            for x, n in new.items():
                back[re.sub(rf"\b{fresh}\b", name, x)] += n
            new = back
        if len(p) > 2 and verb in ("remove", "move", "replace") or op == "object.remove":    # элемент целиком и ссылки на него
            said.append(rf"[\[/. ]{name}([\]/.|]|$)")
        for key in (XML.get(k, k) for k, _ in passed(args)):
            said.append(rf"(\[{name}\](/Properties)?|:)/{key}\b")
        said.append(rf"\[{name}\]/{noun}\b")
        said += [rf"[\[/. ]{re.escape(w)}([\]/.|]|$)" if re.fullmatch(r"[\w.]+", w) else re.escape(w) for w in words(args)]
    filled = {x.split(" = ")[0].rpartition("/")[0] + " = |" for x in new}    # пустой раздел, в котором появился первый элемент
    out = sorted(x[:300] for x in old - new if x not in filled and not any(re.search(r, x, re.I) for r in said))
    have, known = parts(old), repr(s[2:]) + origin
    for x, n in sorted((parts(new) - have).items()):
        up, _, name = x[:-1].rpartition("[")
        above, file = up[:up.rfind("]") + 1], x.split(":/")[0]
        inside = above not in have if above else not was.get(file)    # внутри новой части или нового файла: их наполняет сама операция
        if have[x] or n > 1:
            out.append(f"записано не один раз: {x[:300]}")
        elif (not inside or re.search(r"/ChildObjects/\w+$", up)) and not re.search(rf"(?<!\w){re.escape(name)}(?!\w)", known):
            out.append(f"появилось: {x[:300]}")
    return out


def visible(name: str, v: Any, added: str) -> bool:
    """Значение попало в изменённые строки. По короткому или пустому значению этого не понять."""
    if isinstance(v, bool):
        return re.search(rf"(?i)<(\w+:)?{name}>{v}<", added) is not None
    if isinstance(v, (dict, list)):
        return False
    text = str(v).split(":")[-1]
    return len(text) > 2 and all(x.strip() in added for x in text.split("\n"))


def owner(path: str) -> str:
    """Объект, которому принадлежит файл выгрузки."""
    back = {v: k for k, v in FOLDER.items()}
    p = path.split("/")
    return f"{back[p[0]]}.{p[1].removesuffix('.xml')}" if len(p) > 1 and p[0] in back else ""


def torn(chunks: list[Any], was: dict[str, bytes | None], now: dict[str, bytes | None]) -> list[str]:
    """Чем diff плана расходится с файлами до и после записи. Файл показан куском подряд, а всё вне куска обязано совпадать."""
    said: dict[tuple[str, str], list[dict[str, Any]]] = {}
    out = []
    try:
        for c in chunks:
            said.setdefault((c["path"], c["side"]), []).append(c)
        for p in sorted(was.keys() | now.keys()):
            ends = []
            for side, data in (("before", was.get(p)), ("after", now.get(p))):
                rows, there, data = said.pop((p, side), []), data is not None, data or b""
                lo = at = rows[0]["rangeStart"] if rows else 0
                for c in rows:
                    text = base64.b64decode(c["content"]) if c["encoding"] == "base64" else c["content"].encode()
                    if (c["startByte"], c["endByte"]) != (at, at + len(text)) or data[at:at + len(text)] != text:
                        out.append(f"{p} {side}: байты {c['startByte']}-{c['endByte']} не те, что в файле")
                    if c["encoding"] not in ("utf8", "base64") or c.get("pathEncoding", "utf8") != "utf8":
                        out.append(f"{p} {side}: кодировка {c['encoding']}, у пути {c.get('pathEncoding')}")
                    at += len(text)
                if {(c["present"], c["totalBytes"], c["rangeStart"], c["rangeEnd"]) for c in rows} != {(there, len(data), lo, at)}:
                    out.append(f"{p} {side}: показано до байта {at}, в файле {len(data)}" if rows else f"{p} {side}: не показано")
                ends += [data[:lo], data[at:]]
            if ends[:2] != ends[2:]:
                out.append(f"{p}: отличие вне показанного")
    except (AttributeError, KeyError, TypeError, ValueError) as e:
        return [f"кусок не той формы: {type(e).__name__}: {e}"]
    return out + [f"{p} {side}: файл не изменён" for p, side in said]


def touched(do: Iterable[Any], was: dict[str, bytes | None], now: dict[str, bytes | None]) -> set[str]:
    """Слова операций, путей изменённых файлов и строк, которые в этих файлах стали другими. Имя соседней части, где всё прежнее, сюда не попадает."""
    old, new = (sum((facts(p, d) for p, d in files.items()), Counter()) for files in (was, now))
    return set(re.findall(r"\w+", "\n".join([str(do), *now, *(old - new), *(new - old)])))


def present(z: str, words: set[str]) -> bool:
    """Часть объекта, названная в адресе последней, названа и в операции или в том, что изменилось. У модуля и события последним идёт вид, а не имя."""
    p = z.split(":")[-1].split(".")
    return len(p) < 3 or p[-2] in ("Module", "Event") or p[-1] in words


def named(told: list[str], set_: str, now: set[str], files: set[str], words: set[str], exact: Iterable[str] = ()) -> tuple[list[str], list[str], list[str]]:
    """Что назвал ответ: (все адреса, изменённые файлы без адреса, адреса несуществующих объектов и частей, повторы и расхождения с точным списком)."""
    under = lambda z, o: z == o or z.startswith(o + ".")  # noqa: E731
    own = {p: f"{set_}:{o}" for p in files if (o := owner(p))}
    whole = f"{set_}:Configuration"
    quiet = [p for p in now if p in own and not any(under(z, own[p]) and (".Module." not in z or p.endswith(".bsl")) for z in told)]    # адрес модуля описателя не называет
    known = lambda z: z == whole or re.fullmatch(r"[\w-]+:\w+(\.\w+)+", z) and any(under(z, o) for o in own.values()) and present(z, words)  # noqa: E731
    want = [f"{set_}:{z}" for z in exact] or told
    return sorted(set(told)), sorted({*quiet, *want} - {*told}), sorted({z for n, z in enumerate(told) if not known(z) or z in told[:n] or z not in want})


def current(b: Bench) -> dict[str, bytes | None]:
    from .server import snapshot
    now = snapshot(b.ws)
    return {p: now.get(p) for p in now.keys() | b.was.keys() if now.get(p) != b.was.get(p)}


def first(b: Bench, left: dict[str, bytes | None]) -> str:
    out = []
    for p, d in sorted(left.items())[:4]:
        x, y = b.was.get(p), d
        if x is None or y is None:
            out.append(f"{p}: {'лишний файл' if x is None else 'файла нет'}")
            continue
        for n, (m, k) in enumerate(zip(x.split(b"\n"), y.split(b"\n")), 1):
            if m != k:
                out.append(f"{p}:{n}: было {m.decode('utf-8', 'replace').strip()[:110]!r}, стало {k.decode('utf-8', 'replace').strip()[:110]!r}")
                break
        else:
            out.append(f"{p}: длина {len(x)} → {len(y)}")
    return "\n".join(out)
