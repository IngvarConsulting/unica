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

Чтобы повторить «Отбор по ролям» в редакторе командного интерфейса
конфигурации, используй только `unica.view`. Отбор меняет список строк
в редакторе. Сохранённая видимость раздела на этот список не влияет.

1. В `main:Configuration` прочитай `props.interface.subsystemOrder`.
   В ветви `main:Subsystem` собери все верхние подсистемы. Сопоставь
   техническое имя `title` с адресом `at` в том же наборе исходников.
   При наличии `cursor` повторяй запрос с тем же `at`
   и полученным `cursor`. Так же читай все страницы прав ролей.
2. При ручном порядке возьми адреса из `subsystemOrder` и дополни список
   отсутствующими в нём верхними подсистемами из коллекции. Для каждого адреса проверь
   `props.IncludeInCommandInterface`. Оставь только строковое значение
   `"true"`. Если отбор не установлен, верни полученный список.
3. Для каждой выбранной роли открой её ветвь `Right`. В строках с
   `props.objectKind = "Subsystem"` сопоставь весь `title` с именем
   верхней подсистемы. Вложенные подсистемы пропусти. Адрес записи права
   разбирать не нужно.
4. В корректной выгрузке Конфигуратора у подсистемы одно право, `View`.
   Поэтому `props.allowedCount = 1` означает разрешение. Объедини разрешённые
   адреса всех выбранных ролей и отфильтруй список из шага 2 по этому
   множеству, сохранив порядок. Если ни одна роль не разрешает раздел,
   пропусти его. При отсутствии разрешений верни пустой список.

Проверка на платформе 8.3.27.2490 с ручным порядком. Роль First разрешает
Alpha, Hidden и Extra. У Alpha снят флаг видимости, Hidden исключена из
командного интерфейса, Extra отсутствует в сохранённом порядке. В редакторе
остаются Alpha и Extra. Если добавить роль Second с доступом к Beta,
стоящей перед Alpha, результатом будет Beta, Alpha, Extra.
