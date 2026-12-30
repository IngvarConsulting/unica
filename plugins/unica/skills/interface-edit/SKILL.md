---
name: interface-edit
description: Настройка командного интерфейса подсистемы 1С. Используй когда нужно скрыть или показать команды, разместить в группах, настроить порядок
argument-hint: <at> <ops>
allowed-tools:
  - Read
  - Glob
---

# /interface-edit — правка командного интерфейса

## MCP routing

- Preferred path: use MCP `unica` tool `unica.apply` с операциями
  `commandVisibility.set`, `commandPlacement.set`, `commandOrder.set`,
  `groupOrder.set` и `subsystemOrder.set`.
- Do not call internal MCP/CLI adapters directly. They are hidden behind
  `unica` and synchronized by the orchestrator.
- Интерфейс называет адрес: `args.at` вида
  `<набор>:Subsystem.<Имя>.Interface`, а порядок команд — адрес группы
  `…Interface.Group.<Группа>`. Имя группы с точкой (`CommandGroup.Цены`)
  пишется в адресе с `\.`: `…Group.CommandGroup\.Цены` (в JSON —
  `CommandGroup\\.Цены`); `unica.view` ветви `Group` отдаёт готовые адреса.
  Пути к `CommandInterface.xml` наружу
  нет; путь из диффа или лога переводит в адрес аварийный `unica.resolve`.
- Сначала вызови `unica.apply` с `at` и `ops`: это план без записи.
  Когда пользователь поручил внести эту правку, вызови `unica.apply` только
  с `executionToken` из `data.executionToken` успешного плана.

**Команда лежит в аргументах, а не в адресе.** Имя команды в интерфейсе — это
ссылка на команду, живущую в другом месте (`CommonCommand.Печать`,
`Catalog.Валюты.Command.Создать`). Адрес несёт интерфейс, потому что предмет
правки — место, которое подсистема команде отводит, а не сама команда.

## Операции

| Операция | `at` | `args` | Секция файла |
|---|---|---|---|
| `commandVisibility.set` | `…Subsystem.<Имя>.Interface` | `items: [{command, visible}]` | `CommandsVisibility` |
| `commandPlacement.set` | `…Subsystem.<Имя>.Interface` | `items: [{command, group?, placement?}]` | `CommandsPlacement` |
| `commandOrder.set` | `…Subsystem.<Имя>.Interface.Group.<Группа>` | `values: {commands: […]}` | `CommandsOrder` |
| `groupOrder.set` | `…Subsystem.<Имя>.Interface` | `values: {groups: […]}` | `GroupsOrder` |
| `subsystemOrder.set` | `<набор>:Configuration` | `values: {subsystems: […]}` | `SubsystemsOrder` |

Вложенная подсистема адресуется всей цепочкой:
`main:Subsystem.Администрирование.Subsystem.КонтрольРаботыПользователей.Interface`.
Одноимённая подсистема в другом месте целью не становится.

**Порядок подсистем верхнего уровня метит в корень конфигурации.** Корневой
документ несёт единственную секцию, поэтому узла у него нет — он описан
свойством корня. На интерфейсе подсистемы `subsystemOrder.set` отклоняется.

**Порядок — перестановка сохранённого состава.** Три операции порядка
принимают полную последовательность тех же элементов, что уже сохранены:
у `commandOrder.set` — команд группы адреса, у `groupOrder.set` — групп,
у `subsystemOrder.set` — подсистем. Пропуск, повтор или лишний элемент
отклоняются без записи: пропуск не удаляет настройку. Прочитай текущий
порядок в `unica.view` и переставь его. Если порядка ещё нет, список
задаёт его впервые. Порядок других групп и остальные секции файла
не меняются. Прежний `values.group` отклоняется с `bad_value`, `next` ведёт
к адресу группы.

**Каждая операция правит свою секцию и ничью больше.** В частности, правка
видимости касается только общего значения: переопределения по ролям в том же
блоке остаются нетронутыми. Их число видно в чтении полем `roleOverrides` —
если оно не ноль, `visible` не вся правда о видимости команды.

## Порядок

1. Найди подсистему: `unica.search {corpus: "names", kind: "Subsystem"}`.
2. Прочти интерфейс: `unica.view {at: "…Subsystem.<Имя>.Interface"}` — ветви
   `Command`, `Group` и `Subsystem` показывают команды, порядок групп и
   порядок дочерних подсистем.
3. Предпросмотр: `unica.apply` с `at` и `ops`; ответ несёт план и `data.executionToken`.
4. Применение: вызов только с `executionToken` из `data.executionToken` успешного плана.

## Примеры

### Скрыть одну команду и показать другую

```json
{
  "jsonrpc": "2.0",
  "method": "tools/call",
  "params": {
    "name": "unica.apply",
    "arguments": {
      "at": "main:Subsystem.Продажи",
      "ops": [
        {
          "op": "commandVisibility.set",
          "args": {
            "at": "main:Subsystem.Продажи.Interface",
            "items": [
              {"command": "Catalog.Товары.StandardCommand.OpenList", "visible": false},
              {"command": "Report.Продажи.Command.Отчёт", "visible": true}
            ]
          }
        }
      ]
    }
  }
}
```

### Разместить команду и задать порядок в группе

Пример задаёт порядок группы, у которой его ещё нет. Если порядок уже
сохранён, `commands` перечисляет ровно его команды в новом порядке:
только что размещённую команду в сохранённый порядок группы так не добавить,
такой список отклоняется.
Сначала получи план этого изменения:

```json
{
  "jsonrpc": "2.0",
  "method": "tools/call",
  "params": {
    "name": "unica.apply",
    "arguments": {
      "at": "main:Subsystem.Продажи",
      "ops": [
        {
          "op": "commandPlacement.set",
          "args": {
            "at": "main:Subsystem.Продажи.Interface",
            "items": [
              {
                "command": "Report.Продажи.Command.Отчёт",
                "group": "NavigationPanelImportant"
              }
            ]
          }
        },
        {
          "op": "commandOrder.set",
          "args": {
            "at": "main:Subsystem.Продажи.Interface.Group.NavigationPanelImportant",
            "values": {
              "commands": [
                "Report.Продажи.Command.Отчёт",
                "Catalog.Товары.StandardCommand.OpenList"
              ]
            }
          }
        }
      ]
    }
  }
}
```

Для исполнения передай `data.executionToken` из этого успешного плана:

```json
{
  "jsonrpc": "2.0",
  "method": "tools/call",
  "params": {
    "name": "unica.apply",
    "arguments": {
      "executionToken": "<data.executionToken из успешного плана>"
    }
  }
}
```

### Порядок подсистем верхнего уровня

```json
{
  "jsonrpc": "2.0",
  "method": "tools/call",
  "params": {
    "name": "unica.apply",
    "arguments": {
      "at": "main:Configuration",
      "ops": [
        {
          "op": "subsystemOrder.set",
          "args": {
            "at": "main:Configuration",
            "values": {"subsystems": ["Subsystem.Продажи", "Subsystem.Склад"]}
          }
        }
      ]
    }
  }
}
```

## Отбор разделов по ролям

«Отбор по ролям» определяет состав строк в редакторе конфигурации.
Снятый флаг видимости раздела не исключает его из этого списка.
Для чтения используй `unica.view`. Настройки интерфейса менять не нужно.

1. В `main:Configuration` прочитай `props.interface.subsystemOrder`.
   В ветви `main:Subsystem` собери все верхние подсистемы. Сопоставь
   техническое имя `title` с адресом `at` в том же наборе исходников.
   При наличии `cursor` повторяй запрос с тем же `at` и полученным
   `cursor`. Так же читай все страницы прав ролей.
2. При ручном порядке возьми адреса из `subsystemOrder` и дополни список
   отсутствующими в нём верхними подсистемами. Оставь разделы, у которых
   `props.IncludeInCommandInterface` равно строке `"true"`. Если отбор
   не установлен, верни этот список.
3. Для каждой выбранной роли открой ветвь `Right`. В строках с
   `props.objectKind = "Subsystem"` сопоставь весь `title` с именем
   верхней подсистемы. Вложенные подсистемы пропусти. Адрес записи права
   разбирать не нужно.
4. В проверенной выгрузке у подсистемы одно право, `View`.
   `props.allowedCount = 1` означает явное разрешение,
   `props.deniedCount = 1` — явный запрет для этой роли.
   Если записи нет, результат зависит от флага роли `setForNewObjects`.
   При `false` роль не даёт доступа, при `true` раздел доступен.
5. Сохрани порядок шага 2 и включи раздел один раз, если его разрешает
   хотя бы одна выбранная роль. Если доступ зависит от неизвестного
   `setForNewObjects`, укажи роль и раздел, для которых не хватает данных.
   Не считай отсутствие записи запретом и не выдавай неполный список за точный.

`unica.view` не показывает значение `setForNewObjects` в узле роли.
По счётчикам прав его определить нельзя. Для точного ответа в спорном
случае уточни значение флага в Конфигураторе.

### Проверка в Конфигураторе 8.3.27.2490

При ручном порядке и `setForNewObjects=false` у выбранных ролей достаточно
объединить явные разрешения. В примере роль First разрешает Alpha, Hidden
и Extra. У Alpha снят флаг видимости, Hidden исключена из командного
интерфейса, Extra отсутствует в сохранённом порядке. Остаются Alpha и Extra.
Роль Second добавляет Beta перед Alpha.

В отдельном опыте у Second установили `setForNewObjects=true` и выбрали
только эту роль. Delta и Beta включены в интерфейс, обе видимы и входят
в ручной порядок. У Delta нет записи `View`, у Beta задан явный запрет.
Редактор показал Delta, Alpha, NoneRight и Extra. В `Right` пришла только
Beta с `allowedCount = 0` и `deniedCount = 1`. Отбор только по явным
разрешениям дал бы пустой список.
