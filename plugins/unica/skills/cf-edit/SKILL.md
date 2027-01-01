---
name: cf-edit
description: Точечное редактирование конфигурации 1С. Используй когда нужно изменить свойства конфигурации, добавить или удалить объект из состава, настроить роли по умолчанию, поменять раскладку панелей, настроить начальную страницу
argument-hint: -ConfigPath <path> -Operation <op> -Value <value>
allowed-tools:
  - Bash
  - Read
  - Write
  - Glob
---

# /cf-edit — редактирование конфигурации 1С

## MCP routing

- Preferred path: use MCP `unica` tool `unica.apply` по адресу корня набора (`<набор>:Configuration`): свойства правит `props.set`, состав — `object.create`/`object.remove`, порядок подсистем верхнего уровня — `subsystemOrder.set`; остальной командный интерфейс — на интерфейсе подсистемы через `/unica:interface-edit`.
- Do not call internal MCP/CLI adapters directly. They are hidden behind `unica` and synchronized by the orchestrator.
- Сначала вызови `unica.apply` с `at` и `ops`: это план без записи.
  Когда пользователь поручил внести эту правку, вызови `unica.apply` только
  с `executionToken` из `data.executionToken` успешного плана.
- Vendor support guard runs inside `unica`; if it blocks a locked/read-only supported object, prefer CFE/release-support or an explicit support-state change plan instead of editing raw support metadata.

Точечное редактирование Configuration.xml: свойства, состав ChildObjects, роли по умолчанию.

## Адрес и операции

Цель — корень набора: `<набор>:Configuration`. Что именно словарь пишет на этом
узле, называет `unica.view {at}` в словаре `can`; ниже — те операции, которыми
выражается предмет этого скилла:

| Операция | Предмет |
|---|---|
| `props.set` | свойства корня: версия, поставщик, режим совместимости и прочие пары «ключ — значение» |
| `object.create`, `object.remove` | состав конфигурации: объект метаданных заводится по виду и имени, снимается по своему адресу; общий макет снимается тем же `object.remove` |
| `subsystemOrder.set` | порядок подсистем верхнего уровня: `values: {subsystems: […]}`; правила перестановки — в `/unica:interface-edit` |
| `panels.set` | раскладка панелей: области `top`, `left`, `right`, `bottom`, в каждой панели и группы панелей |
| `homePage.set` | начальная страница: шаблон и формы левой и правой колонок |

```json
{
  "jsonrpc": "2.0",
  "method": "tools/call",
  "params": {
    "name": "unica.apply",
    "arguments": {
      "at": "main:Configuration",
      "ops": [
        {"op": "props.set", "args": {"values": {"version": "1.0.0.1", "vendor": "Фирма"}}}
      ]
    }
  }
}
```

Применение — вызов только с `executionToken` из `data.executionToken` успешного плана.

Перечень свойств и значения перечислений `props.set` берёт из схемы `values`
в `can` корня. В обычной конфигурации `Name` меняет имя с сохранением UUID
и адреса `<набор>:Configuration`. Чтобы сменить основной язык, выбери
зарегистрированный объект из ветви `Language` и передай его адрес в
`defaultLanguage`, например `main:Language.English`. В `scriptVariant` передай
`Russian` или `English`. Вариант задаёт синтаксис, который Unica использует
при генерации новых модулей. Существующие переводы сохраняются.

Для корня расширения проверь его `Can.props.set`. `scriptVariant` меняет
вариант самого расширения. `defaultLanguage` доступен на корне основной
конфигурации.

Назначения хранилищ настроек читай в `<набор>:Configuration.Relation`.
Чтобы изменить назначение, передай в `props.set` поле с именем связи и адрес
зарегистрированного `SettingsStorage` того же набора. Например,
`reportsVariantsStorage` принимает `main:SettingsStorage.ВариантыОтчётов`.
Пустая строка очищает только выбранное назначение.

Синоним и другие многоязычные строки передаются одной строкой
в форме НСтр, например `ru = 'Учёт'; en = 'Accounting'`: это полное
значение, языков, которых в строке нет, после записи нет. Текст без кода
языка отклоняется.

`commandVisibility.set`, `commandPlacement.set`, `commandOrder.set` и
`groupOrder.set` на `<набор>:Configuration` отклоняются: их адрес —
интерфейс подсистемы, например `main:Subsystem.Продажи.Interface`, а у
`commandOrder.set` — группа этого интерфейса (`…Interface.Group.<Группа>`);
вложенная подсистема адресуется всей цепочкой. Маршрута `main:Interface`
у корня нет.
Эти правки описаны в `/unica:interface-edit`.

`panels.set` и `homePage.set` заменяют раскладку целиком. Пропущенная
колонка станет пустой. Если не передать `mainSectionCommandInterface`,
положение команд основного раздела сохранится. Текущая раскладка лежит
в `view` корня, в `panels` и
`homePage`, и принимается операцией обратно как есть. Если в `panels` есть
`unknown` — панели, которых Unica не знает, — `panels.set` отказывает, а не
теряет их. У корня расширения
этих операций нет.

## Операции

| Операция | Формат Value | Описание |
|----------|-------------|----------|
| `modify-property` | `Ключ=Значение` (batch `;;`) | Изменить свойство |
| `add-childObject` | `Type.Name` (batch `;;`) | Зарегистрировать уже существующий файл объекта в ChildObjects. Для создания нового объекта используй `/unica:meta-add`, `/unica:role-edit` (`role.create`), `/unica:subsystem-edit` (`subsystem.create`) — они регистрируют автоматически |
| `remove-childObject` | `Type.Name` (batch `;;`) | Удалить объект из ChildObjects |
| `set-panels` | JSON-объект (см. [reference.md](reference.md)) | Перезаписать `Ext/ClientApplicationInterface.xml` (раскладка панелей) |
| `set-home-page` | JSON-объект (см. [reference.md](reference.md)) | Перезаписать `Ext/HomePageWorkArea.xml` (начальная страница) |

Допустимые значения свойств, формат DefinitionFile (JSON), каноничный порядок: [reference.md](reference.md)

## Примеры

### Изменить версию и поставщика

```json
{
  "op": "props.set",
  "args": {"values": {"version": "1.0.0.1", "vendor": "Фирма"}}
}
```

### Добавить объект в состав

```json
{
  "op": "object.create",
  "args": {"values": {"kind": "Catalog", "name": "Товары"}}
}
```

### Снять объект из состава

```json
{
  "op": "object.remove",
  "args": {"at": "main:Catalog.Товары"}
}
```

В Git-проекте план удаления использует снимок после `git add`. Если нового
объекта нет в индексе или удаление затронет изменения состава конфигурации
вне индекса, подготовка плана завершится отказом. Предложи пользователю
проверить изменения и добавить в индекс объект и его регистрацию.
После этого запроси план заново. Коммит не требуется.

Перед удалением роли, общей формы, хранилища настроек или языка основной
конфигурации проверь назначения в корне. Если объект назначен, отказ
покажет адрес, например `main:Configuration`, и имя свойства.
Сначала поменяй назначение отдельной операцией. Для роли по умолчанию
передай `defaultRoles` со списком оставшихся ролей. Для трёх форм отчёта
используй `form.set` на корне. Для основного языка выбери другой
зарегистрированный язык. Доступные правки показывает `Can` корня.
После смены назначения повтори `object.remove`.

### Раскладка панелей

Панели: `sections`, `open`, `favorites`, `history`, `functions` и `tools`.
Каждая стоит в раскладке один раз, `tools` — только в `top`. Массив имён —
группа панелей; не названная область остаётся пустой.

```json
{
  "op": "panels.set",
  "args": {"values": {"top": [["tools", "open"]], "left": ["sections"]}}
}
```

### Начальная страница

Шаблон — `OneColumn`, `TwoColumnsEqualWidth` или `TwoColumnsVariableWidth`;
у `OneColumn` есть только `left`. Форма — `CommonForm.Ф` или
`Вид.Имя.Form.Ф`, роль — `Role.Р`; и форма, и роль должны существовать в
наборе, иначе план отказывает; форма, которую создаёт тот же `apply`,
идёт раньше `homePage.set`. Ссылку, уже стоящую на странице (платформа
пишет некоторые формы идентификатором), операция принимает как прочитанную.
`height` по умолчанию 10, `common` — видимость для ролей вне списка, по
умолчанию `true`.

Чтобы переместить команды основного раздела, прочитайте `main:Configuration`.
Скопируйте `data.props.homePage` в `args.values` и измените только
`mainSectionCommandInterface`. Сохраните шаблон и колонки с настройками
видимости. В `main:Configuration.Can.homePage.set` список значений доступен
в `data.props.contract.argsSchema.properties.values.properties.mainSectionCommandInterface.enum`.

- `Top` — сверху.
- `Bottom` — снизу.
- `DontUse` — не показывать. Это значение возвращается и для страницы
  без явной настройки. Если самой страницы нет, `homePage` равен `null`.

Если у элемента `MACommandInterfaceDisplays` есть дополнительные атрибуты
или одноимённый элемент принадлежит другому пространству имён, `homePage.set`
возвращает `invalid_source` на этапе предпросмотра. Файл остаётся без изменений
даже при смене только шаблона.

```json
{
  "op": "homePage.set",
  "args": {"values": {
    "template": "TwoColumnsEqualWidth",
    "mainSectionCommandInterface": "Bottom",
    "left": [{"form": "main:CommonForm.ОбщаяФорма", "height": 15,
              "common": false, "roles": [{"role": "Role.SalesReader", "visible": true}]}],
    "right": [{"form": "main:DataProcessor.Обработка.Form.Форма"}]
  }}
}
```

### Назначения использования и роли по умолчанию

На корне обычной конфигурации передай в `props.set` полный список для каждого
поля, которое меняешь. Порядок элементов сохраняется. Пустой массив очищает
указанный список, а пропущенное поле сохраняет прежнее значение. В
`usePurposes` укажи различные назначения из схемы `Can.props.set`. Для
`defaultRoles` укажи адреса зарегистрированных ролей того же набора.

```json
{
  "at": "main:Configuration",
  "ops": [{
    "op": "props.set",
    "args": {"values": {
      "usePurposes": ["MobilePlatformApplication", "PlatformApplication"],
      "defaultRoles": ["main:Role.Reader"]
    }}
  }]
}
```
