---
name: form-compile
description: Создание управляемой формы 1С с нуля через form.add и наполнение по адресам. Используй для выбора операций по описанию формы, в том числе по JSON.
allowed-tools:
  - Bash
  - Read
  - Write
  - Glob
---

# /form-compile — Создание управляемой формы

## MCP routing

- Preferred path: use MCP `unica` tool `unica.apply`: форма заводится
  операцией `form.add` на объекте-владельце, наполняется `item.add`,
  `attribute.add`, `command.add`, `event.bind`.
- Не зови внутренние адаптеры напрямую: они спрятаны за MCP `unica`.
- Сначала вызови `unica.apply` с `at` и `ops`: это план без записи.
  Когда пользователь поручил внести эту правку, вызови `unica.apply` только
  с `executionToken` из `data.executionToken` успешного плана.
- Словарь операций узла даёт `unica.view {at}` в словаре `can`.

## Шаг 1 — создать форму элемента

Работай на одной учебной копии. В доступном для записи наборе `main`
нужны русский язык (`ru`) и справочник `Валюты` с наименованием.
Имя `УчебнаяФорма` должно быть свободно. Для `unica.view` ниже указаны аргументы,
для планов — вызовы MCP.

Прочитай `unica.view` с аргументами
`{"at":"main:Catalog.Валюты.Can.form.add"}`. Убедись, что доступно
назначение `ObjectForm`. Подготовь план через `unica.apply` на владельце.

```json
{
  "jsonrpc": "2.0",
  "method": "tools/call",
  "params": {
    "name": "unica.apply",
    "arguments": {
      "at": "main:Catalog.Валюты",
      "ops": [
        {"op": "form.add", "args": {"items": [{"name": "УчебнаяФорма", "type": "ObjectForm"}]}}
      ]
    }
  }
}
```

Проверь, что `data.mode` равно `preview`, а `data.executable` равно
`true`. Подтверди план через `unica.apply`. Передай только
`executionToken` со значением из `data.executionToken` этого ответа.
Дождись `data.mode = published`. Операция регистрирует форму, создаёт
описание, `Form.xml` и `Module.bsl`. Если назначение по умолчанию
свободно, операция заполняет его.

## Шаг 2 — найти форму и наполнить её

Выполни по порядку три вызова `unica.view`.

1. `{"at":"main:Catalog.Валюты"}` — найди в `data.branches` адрес коллекции форм.
2. `{"at":"main:Catalog.Валюты.Form"}` — в `data.items` найди
   `УчебнаяФорма` и возьми её `at`. В этом примере это
   `main:Catalog.Валюты.Form.УчебнаяФорма`.
3. `{"at":"main:Catalog.Валюты.Form.УчебнаяФорма.Attribute"}` — проверь,
   что у реквизита `Объект` в `props` указаны `isMain: true` и
   `type: "CatalogObject.Валюты"`. Форма элемента уже содержит этот
   реквизит. Используй его для привязки поля.

На полученном адресе формы подготовь второй план через `unica.apply`.

```json
{
  "jsonrpc": "2.0",
  "method": "tools/call",
  "params": {
    "name": "unica.apply",
    "arguments": {
      "at": "main:Catalog.Валюты.Form.УчебнаяФорма",
      "ops": [
        {"op": "props.set", "args": {"values": {"Title": "ru = 'Валюта'", "AutoTitle": false, "Width": 60}}},
        {"op": "item.add", "args": {"items": [{"name": "Наименование", "type": "InputField", "path": "Объект.Наименование"}]}}
      ]
    }
  }
}
```

Проверь второй план так же, как первый. Подтверди его через `unica.apply`
только с новым `executionToken` из второго ответа. После `published`
проверь результат.

- `unica.view {"at":"main:Catalog.Валюты.Form.УчебнаяФорма"}` — в
  `data.props.title` ожидается `ru = 'Валюта'`, в `data.props.properties`
  — `Width: 60` и `AutoTitle: false`.
- `unica.view {"at":"main:Catalog.Валюты.Form.УчебнаяФорма.Item.Наименование"}`
  — проверь, что `data.props.DataPath` равно `Объект.Наименование`.
- `unica.check {"at":"main:Catalog.Валюты.Form.УчебнаяФорма"}` — ожидаются
  `data.status = passed` и `data.diagnosticCount = 0`.

Заголовок, размеры и поведение самой формы пишет `props.set` на адресе
формы. Допустимые ключи, включая `Title`, `AutoTitle`, `Width`, `Height`,
`Scale` и `WindowOpeningMode`, возьми из `….Form.<Форма>.Can.props.set`. Заголовок
без `AutoTitle: false` платформа показывает вместе с представлением объекта.

Элементы внутрь группы добавляет `item.add` на адресе группы
(`….Form.УчебнаяФорма.Item.<Группа>`), обработчик события — `event.bind`
на адресе события (`….Item.<Поле>.Event.OnChange`). Группа, созданная
в том же вызове, принимает элементы следующей операции с этим `args.at`.

## Как перейти от описания формы к операциям

Если на входе JSON, разбери его по разделам [справочника DSL](../../references/specs/form-dsl-spec.md).
Целиком передать описание формы в `unica.apply` нельзя. Для точечной правки
готовой формы используй [form-edit](../form-edit/SKILL.md).

В таблице `F` обозначает полный адрес формы, например
`main:Catalog.Валюты.Form.УчебнаяФорма`. Заглавные буквы после имени
ветви замени именами из `unica.view`. Перед записью проверь `can` на цели
и прочитай `<адрес>.Can.<операция>`. Например, для поля внутри группы
запроси `main:Catalog.Валюты.Form.УчебнаяФорма.Item.Группа.Can.item.add`.

| Раздел DSL | Адрес и действие | Ограничение |
|---|---|---|
| 1. Форма | `form.add` на владельце, `form.remove` на `F` | Назначение формы по умолчанию меняет `form.set` на владельце. |
| 2. Свойства | `F.Can.props.set` для свойств `Form.xml`, `F.Metadata` для описания формы | Состав команд и мобильную панель читай в `F.Setting.CommandSet` и `F.Setting.MobileDeviceCommandBarContent`. |
| 3. События | `F.Event.E` или `F.Item.I.Event.E` | `event.bind` задаёт привязку, `event.implement` пишет и процедуру. Укажи имя обработчика явно. |
| 4. Элементы | `item.add` на `F` или контейнере, `item.move` и `item.remove` на `F.Item.I` | Ищи элемент по имени от корня формы независимо от вложенности. Общей операции `item.set` нет. |
| 4. Свойства и оформление | Сверь расположение, видимость и оформление с видом элемента в `Can.item.add` контейнера | `userVisible` принимает булево значение. Карта ролей не подходит. `backColor` и `font` доступны для кнопки. |
| 4, 9. Служебные элементы | Найди автоматическую панель среди `F.Item` и добавь кнопку через `item.add` на панели | Вложенные `commandBar`, `contextMenu`, `extendedTooltip` и `on` в `item.add` отклоняются. |
| 5. Реквизиты | `attribute.add` на `F`, `attribute.set` и `attribute.remove` на `F.Attribute.A` | `attribute.set` меняет только тип. Для проверки заполнения при создании используй `fillChecking` со значением `ShowError`. |
| 5. Колонки данных | `column.add` на `F.Attribute.A` типа `ValueTable`, `props.set` для типа на `F.Attribute.A.Column.C` | Удаления отдельной колонки нет. Видимое поле таблицы добавляй через `item.add`. |
| 5. Диаграмма, планировщик, динамический список | Проверь `F.Can.attribute.add` перед созданием реквизита | Тип `DynamicList` не даёт возможности передать блок `settings`. Блоки `chart` и `planner` также не принимаются. |
| 6. Параметры | Читай `type` и `isKey` на `F.Parameter.P` | Добавление, изменение и удаление параметров формы недоступны. |
| 7. Команды | `command.add` на `F`, чтение на `F.Command.K` | Задай `action` явно, иначе используется имя команды. Операция не пишет `use`, `functionalOptions`, `currentRowUse`, `table`, `modifiesSavedData`. Изменения и удаления команды нет. |
| 7b. Командный интерфейс | Читай `F.Setting.CommandInterface` и переходи по адресам из ответа | Дерево настроек доступно только для чтения. |
| 7c. Условное оформление | Читай правила в `F.Setting.ConditionalAppearance.Item` | Запись правил оформления формы недоступна. |
| 8. Типы | Передавай `type` в операции над реквизитом или колонкой | При замене укажи полный состав типа, включая сохраняемые варианты. |
| 9. Автогенерация | Проверь результат через `unica.view` и `unica.check` на `F` | Идентификаторы и пространства имён XML формирует Unica. Не передавай их как аргументы операции. |

Дальше приведены примеры внутреннего формата. В `item.add` передавай
`name` и `type` каждого элемента, как в шаге 2. Для HTML-поля укажи
`type: "HTMLDocumentField"`. Неизвестный ключ в аргументах операции
даёт `bad_value` до записи.

## JSON DSL — справка

### Структура верхнего уровня

```json
{
  "title": "Заголовок формы",
  "properties": { "autoTitle": false, ... },
  "events": { "OnCreateAtServer": "ПриСозданииНаСервере" },
  "excludedCommands": ["Reread"],
  "elements": [ ... ],
  "attributes": [ ... ],
  "commands": [ ... ],
  "parameters": [ ... ]
}
```

- `title` — заголовок формы (multilingual). На поверхности его пишет `props.set` формы ключом `Title`
- `properties` — свойства формы: `autoTitle`, `windowOpeningMode`, `commandBarLocation`, `saveDataInSettings`, `width`, `height` и др. На поверхности их пишет `props.set` формы именами XML: `AutoTitle`, `WindowOpeningMode`, `Width`
- `events` — обработчики событий формы (ключ: имя события 1С, значение: непустое строковое имя процедуры). Этот формат не поддерживает `callType`.
- `excludedCommands` — исключённые стандартные команды

### Новые возможности DSL

- Форма отчёта: `reportResult`, `reportFormType`, `reportResultViewMode`.
- Управление выбором: `choiceParameters`, `choiceParameterLinks`, `availableTypes`.
- Служебные элементы и панели: `extendedTooltip`, `commandBar`, `contextMenu`, `mobileCommandBarContent`.
- Ролевое ограничение элементов и команд: `roles`.
- Командный интерфейс и навигация: `CommandInterface`, `NavigationPanel`.
- Специальные визуальные типы: `chart`, `GanttChart`.
- Динамические списки: `dynamicDataRead` в настройках реквизита `DynamicList`.

### Элементы (ключ определяет тип)

| DSL ключ     | XML элемент       | Значение ключа                                    |
|--------------|-------------------|---------------------------------------------------|
| `"group"`    | UsualGroup        | `"horizontal"` / `"vertical"` / `"alwaysHorizontal"` / `"alwaysVertical"` / `"collapsible"` |
| `"input"`    | InputField        | имя элемента                                      |
| `"html"`     | HTMLDocumentField | имя; события `OnClick`, `DocumentComplete`          |
| `"check"`    | CheckBoxField     | имя                                               |
| `"label"`    | LabelDecoration   | имя — надпись-декорация; текст задаётся `title`, гиперссылка `hyperlink` |
| `"labelField"` | LabelField      | имя                                               |
| `"table"`    | Table             | имя                                               |
| `"pages"`    | Pages             | имя                                               |
| `"page"`     | Page              | имя                                               |
| `"button"`   | Button            | имя                                               |
| `"cmdBar"`   | CommandBar        | имя                                               |
| `"autoCmdBar"` | AutoCommandBar формы | имя — наполняет главную АКП формы (id=-1), не попадает в `<ChildItems>` |

### Общие свойства (все типы элементов)

| Ключ | Описание |
|------|----------|
| `name` | Переопределить имя (по умолчанию = значение ключа типа) |
| `title` | Заголовок элемента |
| `visible: false` | Скрыть (синоним: `hidden: true`) |
| `enabled: false` | Сделать недоступным (синоним: `disabled: true`) |
| `readOnly: true` | Только чтение |
| `on: [...]` | События с автоименованием обработчиков (если они допустимы для типа элемента) |
| `handlers: {...}` | Явное задание имён обработчиков: `{"OnChange": "МоёИмя"}` |

### Допустимые имена событий (`on`)

Компилятор отклоняет незарегистрированные события. Имена регистрозависимы — используйте точно как указано.

**Форма** (`events`): `OnCreateAtServer`, `OnOpen`, `BeforeClose`, `OnClose`, `NotificationProcessing`, `ChoiceProcessing`, `ExternalEvent`, `OnReopen`, `OnMainServerAvailabilityChange`, `OnReadAtServer`, `BeforeWrite`, `NewWriteProcessing`, `FillCheckProcessingAtServer`, `BeforeWriteAtServer`, `OnWriteAtServer`, `AfterWriteAtServer`, `AfterWrite`, `BeforeLoadDataFromSettingsAtServer`, `OnLoadDataFromSettingsAtServer`, `OnSaveDataInSettingsAtServer`, `BeforeLoadUserSettingsAtServer`, `OnLoadUserSettingsAtServer`, `OnSaveUserSettingsAtServer`, `OnUpdateUserSettingSetAtServer`, `BeforeLoadVariantAtServer`, `OnLoadVariantAtServer`, `OnSaveVariantAtServer`, `OnChangeDisplaySettings`, `URLProcessing`, `URLListGetProcessing`, `URLGetProcessing`, `NavigationProcessing`

События `OnReadAtServer`, `BeforeWrite`, `BeforeWriteAtServer`, `OnWriteAtServer`, `AfterWriteAtServer` и `AfterWrite` допустимы только при главном реквизите формы постоянного объекта или записи.

<!-- form-event-registry:start -->
| DSL ключ | Допустимые события `on` |
|----------|--------------------------|
| `input` | `OnChange`, `StartChoice`, `Clearing`, `ChoiceProcessing`, `AutoComplete`, `TextEditEnd`, `Opening`, `Creating`, `EditTextChange`, `Tuning`, `StartListChoice`, `MultipleValuesDelete` |
| `check` | `OnChange` |
| `labelField` | `URLProcessing`, `Click`, `OnChange` |
| `table` | `Selection`, `OnActivateRow`, `BeforeAddRow`, `BeforeDeleteRow`, `OnStartEdit`, `OnChange`, `BeforeRowChange`, `AfterDeleteRow`, `OnEditEnd`, `OnActivateCell`, `OnGetDataAtServer`, `Drag`, `DragCheck`, `ValueChoice`, `ChoiceProcessing`, `DragStart`, `BeforeEditEnd`, `BeforeExpand`, `DragEnd`, `OnUpdateUserSettingSetAtServer`, `BeforeCollapse`, `BeforeLoadUserSettingsAtServer`, `OnActivateField`, `RefreshRequestProcessing`, `NewWriteProcessing`, `OnLoadUserSettingsAtServer`, `OnCurrentParentChange`, `OnSaveUserSettingsAtServer`, `URLGetProcessing` |
| `pages` | `OnCurrentPageChange` |
| `page` | — |
| `button` | — |
| `cmdBar` | — |
| `autoCmdBar` | — |
| `group` | — |
<!-- form-event-registry:end -->

### Поле ввода (input)

| Ключ | Описание | Пример |
|------|----------|--------|
| `path` | DataPath — привязка к данным | `"Объект.Организация"` |
| `titleLocation` | Размещение заголовка | `"none"`, `"left"`, `"top"` |
| `multiLine: true` | Многострочное поле | текстовое поле, комментарий |
| `passwordMode: true` | Режим пароля (звёздочки) | поле ввода пароля |
| `choiceButton: true` | Кнопка выбора ("...") | ссылочное поле |
| `clearButton: true` | Кнопка очистки ("X") | |
| `spinButton: true` | Кнопка прокрутки | числовые поля |
| `dropListButton: true` | Кнопка выпадающего списка | |
| `markIncomplete: true` | Пометка незаполненного | обязательные поля |
| `skipOnInput: true` | Пропускать при обходе Tab | |
| `inputHint` | Подсказка в пустом поле | `"Введите наименование..."` |
| `width` / `height` | Размер | числа |
| `autoMaxWidth: false` | Отключить авто-ширину | для фиксированных полей |
| `horizontalStretch: true` | Растягивать по ширине | |

### Чекбокс (check)

| Ключ | Описание |
|------|----------|
| `path` | DataPath |
| `titleLocation` | Размещение заголовка |

### Группа (group)

Значение ключа задаёт ориентацию: `"horizontal"`, `"vertical"`, `"alwaysHorizontal"`, `"alwaysVertical"`, `"collapsible"`.

| Ключ | Описание |
|------|----------|
| `showTitle: true` | Показывать заголовок группы |
| `united: false` | Не объединять рамку |
| `representation` | `"none"`, `"normal"`, `"weak"`, `"strong"` |
| `children: [...]` | Вложенные элементы |

### Таблица (table)

**Важно**: таблица требует связанный реквизит формы типа `ValueTable` с колонками (см. раздел "Связки").

| Ключ | Описание |
|------|----------|
| `path` | DataPath (привязка к реквизиту-таблице) |
| `columns: [...]` | Колонки — массив элементов (обычно `input`) |
| `representation` | `"List"`, `"Tree"` или `"HierarchicalList"` (регистр нормализуется) |
| `autoInsertNewRow: true` | Автоматически добавлять новую строку; `false` является платформенным default и XML-тег не создаёт |
| `changeRowSet: true` | Разрешить добавление/удаление строк |
| `changeRowOrder: true` | Разрешить перемещение строк |
| `height` | Высота в строках таблицы |
| `header: false` | Скрыть шапку |
| `footer: true` | Показать подвал |
| `commandBarLocation` | `"None"`, `"Top"`, `"Auto"` |
| `searchStringLocation` | `"None"`, `"Top"`, `"Auto"` |
| `choiceMode: true` | Режим выбора (для форм выбора) |
| `initialTreeView` | `"ExpandTopLevel"` и др. (иерархические списки) |
| `enableDrag: true` | Разрешить перетаскивание |
| `enableStartDrag: true` | Разрешить начало перетаскивания |
| `rowPictureDataPath` | Путь к картинке строки (напр. `"Список.DefaultPicture"`) |
| `tableAutofill: false` | Управление Autofill внутреннего AutoCommandBar |

### Страницы (pages + page)

| Ключ (pages) | Описание |
|------|----------|
| `pagesRepresentation` | `"None"`, `"TabsOnTop"`, `"TabsOnBottom"` и др. |
| `children: [...]` | Массив `page` |

| Ключ (page) | Описание |
|------|----------|
| `title` | Заголовок вкладки |
| `group` | Ориентация внутри страницы |
| `children: [...]` | Содержимое страницы |

### Кнопка (button)

| Ключ | Описание |
|------|----------|
| `command` | Имя команды формы → `Form.Command.Имя` |
| `stdCommand` | Стандартная команда: `"Close"` → `Form.StandardCommand.Close`; с точкой: `"Товары.Add"` → `Form.Item.Товары.StandardCommand.Add` |
| `defaultButton: true` | Кнопка по умолчанию |
| `type` | `"usual"`, `"hyperlink"`, `"commandBar"` |
| `picture` | Картинка кнопки |
| `representation` | `"Auto"`, `"Text"`, `"Picture"`, `"PictureAndText"` |
| `locationInCommandBar` | `"Auto"`, `"InCommandBar"`, `"InAdditionalSubmenu"` |

### Командная панель (cmdBar)

Дополнительная пользовательская панель команд, размещается как обычный элемент в layout формы.

| Ключ | Описание |
|------|----------|
| `autofill: true` | Автозаполнение стандартными командами |
| `children: [...]` | Кнопки панели |

### Главная автокомандная панель формы (autoCmdBar)

Наполняет встроенную AutoCommandBar формы (id=-1) кастомными кнопками. Указывать только если нужно добавить свои кнопки на главную панель или явно управлять автозаполнением.

| Ключ | Описание |
|------|----------|
| `autofill: true/false` | Автозаполнение стандартными командами |
| `horizontalAlign` | `"Left"` / `"Center"` / `"Right"` |
| `children: [...]` | Кнопки |

```json
{ "autoCmdBar": "ФормаКоманднаяПанель", "autofill": true, "children": [
   { "button": "ИзменитьВыделенные", "command": "ИзменитьВыделенные",
     "locationInCommandBar": "InAdditionalSubmenu" }
]}
```

### Реквизиты (attributes)

Если форме нужен дополнительный реквизит и его ещё нет в коллекции
`Attribute`, добавь операцию в `ops` на адресе формы. Например, для суммы
`Итого` используй такой объект операции.

```json
{"op": "attribute.add", "args": {"items": [{"name": "Итого", "type": "decimal(15,2)"}]}}
```

Примеры описаний реквизитов в DSL

```json
{ "name": "Объект", "type": "DataProcessorObject.Загрузка", "main": true }
{ "name": "Список", "type": "DynamicList", "main": true, "settings": {
    "mainTable": "Catalog.Номенклатура", "dynamicDataRead": true
}}
{ "name": "Итого", "type": "decimal(15,2)" }
{ "name": "Таблица", "type": "ValueTable", "columns": [
    { "name": "Номенклатура", "type": "CatalogRef.Номенклатура" },
    { "name": "Количество", "type": "decimal(10,3)" }
]}
```

- `savedData: true` — сохраняемые данные
- `main: true` — главный реквизит формы (например, основной `*Object.*`, `DynamicList`, `*RecordSet.*`)

### Команды (commands)

```json
{ "name": "Загрузить", "action": "ЗагрузитьОбработка", "shortcut": "Ctrl+Enter" }
```

- `title` — заголовок (если отличается от name)
- `picture` — картинка команды

### Система типов

**Примитивные:**

| DSL                    | XML                                    |
|------------------------|----------------------------------------|
| `"string"` / `"string(100)"` | `xs:string` + StringQualifiers  |
| `"decimal(15,2)"`     | `xs:decimal` + NumberQualifiers        |
| `"decimal(10,0,nonneg)"` | с AllowedSign=Nonnegative           |
| `"boolean"`            | `xs:boolean`                          |
| `"date"` / `"dateTime"` / `"time"` | `xs:dateTime` + DateFractions |

**Ссылочные и объектные (`cfg:Prefix.Name`):**

| DSL | Описание |
|-----|----------|
| `"CatalogRef.XXX"` / `"CatalogObject.XXX"` | Справочник |
| `"DocumentRef.XXX"` / `"DocumentObject.XXX"` | Документ |
| `"EnumRef.XXX"` | Перечисление |
| `"DataProcessorObject.XXX"` / `"ReportObject.XXX"` | Обработка / Отчёт |
| `"InformationRegisterRecordSet.XXX"` | Набор записей регистра сведений |
| `"AccumulationRegisterRecordSet.XXX"` | Набор записей регистра накопления |
| `"DynamicList"` | Динамический список |

Также допустимы: `ChartOfAccountsRef/Object`, `ChartOfCharacteristicTypesRef/Object`, `ChartOfCalculationTypesRef/Object`, `ExchangePlanRef/Object`, `BusinessProcessRef/Object`, `TaskRef/Object`, `AccountingRegisterRecordSet`, `CalculationRegisterRecordSet`, `InformationRegisterRecordManager`, `ConstantsSet`.

**Платформенные:**

| DSL | XML |
|-----|-----|
| `"ValueTable"` | `v8:ValueTable` |
| `"ValueTree"` | `v8:ValueTree` |
| `"ValueList"` | `v8:ValueListType` |
| `"TypeDescription"` | `v8:TypeDescription` |
| `"UUID"` | `v8:UUID` |
| `"FormattedString"` | `v8ui:FormattedString` |
| `"Picture"` / `"Color"` / `"Font"` | `v8ui:*` |
| `"DataCompositionSettings"` | `dcsset:DataCompositionSettings` |
| `"Type1 \| Type2"` | составной тип (несколько `<v8:Type>`) |

**Недопустимые типы (XDTO-ошибка при загрузке):**

> `FormDataStructure`, `FormDataCollection`, `FormDataTree` — runtime-типы 1С, не существуют в XML-схеме. Вместо них используйте `CatalogObject.XXX`, `DocumentObject.XXX`, `DataProcessorObject.XXX`, `ValueTable`, `ValueTree`.

## Связки: элемент + реквизит

Таблица и некоторые поля требуют связанный реквизит. Элемент ссылается на реквизит через `path`.

**Таблица** — элемент `table` + реквизит `ValueTable`:
```json
{
  "elements": [
    { "table": "Товары", "path": "Объект.Товары", "columns": [
      { "input": "Номенклатура", "path": "Объект.Товары.Номенклатура" }
    ]}
  ],
  "attributes": [
    { "name": "Объект", "type": "DataProcessorObject.Загрузка", "main": true,
      "columns": [
        { "name": "Товары", "type": "ValueTable", "columns": [
          { "name": "Номенклатура", "type": "CatalogRef.Номенклатура" }
        ]}
      ]
    }
  ]
}
```

Или, если таблица привязана к реквизиту формы (не к Объект):
```json
{
  "elements": [
    { "table": "ТаблицаДанных", "path": "ТаблицаДанных", "columns": [
      { "input": "Наименование", "path": "ТаблицаДанных.Наименование" }
    ]}
  ],
  "attributes": [
    { "name": "ТаблицаДанных", "type": "ValueTable", "columns": [
      { "name": "Наименование", "type": "string(150)" }
    ]}
  ]
}
```

## Паттерны

### Диалог загрузки файла

```json
{
  "title": "Загрузка из файла",
  "properties": { "autoTitle": false },
  "events": { "OnCreateAtServer": "ПриСозданииНаСервере" },
  "elements": [
    { "group": "horizontal", "name": "ГруппаФайл", "children": [
      { "input": "ИмяФайла", "path": "ИмяФайла", "title": "Файл", "inputHint": "Выберите файл...", "choiceButton": true, "on": ["StartChoice"] },
      { "check": "ПерваяСтрокаЗаголовок", "path": "ПерваяСтрокаЗаголовок" }
    ]},
    { "input": "Результат", "path": "Результат", "multiLine": true, "height": 8, "readOnly": true, "title": "Лог" },
    { "group": "horizontal", "name": "ГруппаКнопок", "children": [
      { "button": "Загрузить", "command": "Загрузить", "defaultButton": true },
      { "button": "Закрыть", "stdCommand": "Close" }
    ]}
  ],
  "attributes": [
    { "name": "Объект", "type": "ExternalDataProcessorObject.ЗагрузкаИзФайла", "main": true },
    { "name": "ИмяФайла", "type": "string" },
    { "name": "ПерваяСтрокаЗаголовок", "type": "boolean" },
    { "name": "Результат", "type": "string" }
  ],
  "commands": [
    { "name": "Загрузить", "action": "ЗагрузитьОбработка", "shortcut": "Ctrl+Enter" }
  ]
}
```

### Мастер (wizard) с шагами

```json
{
  "title": "Мастер настройки",
  "properties": { "autoTitle": false },
  "elements": [
    { "pages": "СтраницыМастера", "pagesRepresentation": "None", "children": [
      { "page": "Шаг1", "title": "Параметры", "children": [
        { "input": "Параметр1", "path": "Параметр1" }
      ]},
      { "page": "Шаг2", "title": "Результат", "children": [
        { "input": "Итог", "path": "Итог", "readOnly": true }
      ]}
    ]},
    { "group": "horizontal", "name": "Навигация", "children": [
      { "button": "Назад", "command": "Назад", "title": "< Назад" },
      { "button": "Далее", "command": "Далее", "title": "Далее >" }
    ]}
  ],
  "attributes": [
    { "name": "Объект", "type": "ExternalDataProcessorObject.Мастер", "main": true },
    { "name": "Параметр1", "type": "string" },
    { "name": "Итог", "type": "string" }
  ],
  "commands": [
    { "name": "Назад", "action": "НазадОбработка" },
    { "name": "Далее", "action": "ДалееОбработка" }
  ]
}
```

### Список с фильтром и таблицей

```json
{
  "title": "Просмотр данных",
  "elements": [
    { "group": "horizontal", "name": "Фильтр", "children": [
      { "input": "Период", "path": "Период", "on": ["OnChange"] },
      { "input": "Организация", "path": "Организация", "on": ["OnChange"] }
    ]},
    { "table": "Данные", "path": "Данные", "changeRowSet": true, "columns": [
      { "input": "Дата", "path": "Данные.Дата" },
      { "input": "Сумма", "path": "Данные.Сумма" },
      { "input": "Комментарий", "path": "Данные.Комментарий" }
    ]}
  ],
  "attributes": [
    { "name": "Объект", "type": "ExternalDataProcessorObject.Просмотр", "main": true },
    { "name": "Период", "type": "date" },
    { "name": "Организация", "type": "string" },
    { "name": "Данные", "type": "ValueTable", "columns": [
      { "name": "Дата", "type": "date" },
      { "name": "Сумма", "type": "decimal(15,2)" },
      { "name": "Комментарий", "type": "string(200)" }
    ]}
  ]
}
```

## Проверка после создания

После применения плана перечитай форму и проверь её через `unica.check`.
Убедись, что видны созданные реквизиты, элементы и команды. Для события
открой его адрес и проверь имя обработчика.

## Верификация

### Проверка корректности XML

```json
{
  "jsonrpc": "2.0",
  "method": "tools/call",
  "params": {
    "name": "unica.check",
    "arguments": {
      "at": "main:Catalog.Валюты.Form.УчебнаяФорма"
    }
  }
}
```

### Сводка структуры формы

```json
{
  "jsonrpc": "2.0",
  "method": "tools/call",
  "params": {
    "name": "unica.view",
    "arguments": {
      "at": "main:Catalog.Валюты.Form.УчебнаяФорма"
    }
  }
}
```

## Особенности для внешних обработок (EPF)

- Runtime идёт через `unica.run`: вызов без `op` отдаёт словарь операций и
контракт каждой — `argsSchema`, `execution`, `previewRequired`,
`dryRunRequired`. Контракт вызова бери оттуда, а не из этого текста;
используй опубликованную `argsSchema`; при `support.state: limited`
разрешено только подмножество `support.supportedArgs`. Недоступной операции
в словаре нет. Для плановой операции сначала проверь результат
`dryRun: true`, затем исполняй запрос с `dryRun: false`. Preview
не фиксирует входы между вызовами. Не обходи контракт прямым runner-ом.

- **Тип главного реквизита**: `ExternalDataProcessorObject.ИмяОбработки` (не `DataProcessorObject`)
- **DataPath**: используйте реквизиты формы (`ИмяРеквизита`), а не `Объект.ИмяРеквизита` — у внешних обработок нет реквизитов объекта в метаданных
- **Ссылочные типы**: `CatalogRef.XXX`, `DocumentRef.XXX` допустимы в XML, но для будущей публикации EPF потребуется база с целевой конфигурацией; runtime-публикацию сначала обнаруживать через `unica.run {}` и использовать `make` только когда он есть в словаре, с аргументами из его `argsSchema`
