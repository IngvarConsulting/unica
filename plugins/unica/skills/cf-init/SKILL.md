---
name: cf-init
description: Создать конфигурацию 1С с нуля. Используй при создании нового набора исходников Designer 2.20
argument-hint: <Имя> <Набор>
---

# Создание пустой конфигурации 1С

## MCP routing

1. Вызови `unica.view {}`, чтобы найти объявленный набор `DESIGNER` типа `CONFIGURATION` и его путь. Для нового набора заранее подготовь [настройки проекта](../../references/tooling/v8project.md) и существующий пустой каталог. В мастере Designer это делает сам Designer.
2. Открой `unica.view {at: "main:Configuration.Can.configuration.create"}` и возьми схему аргументов. Указанный в примере набор замени именем из проекта.
3. Подготовь план `unica.apply` и проверь его по `unica.diff` с выданным токеном.

```json
{
  "jsonrpc": "2.0",
  "id": 1,
  "method": "tools/call",
  "params": {
    "name": "unica.apply",
    "arguments": {
      "at": "main:Configuration",
      "ops": [
        {
          "op": "configuration.create",
          "args": {
            "values": {
              "name": "Проект",
              "formatVersion": "2.20"
            }
          }
        }
      ]
    }
  }
}
```

Затем передай только токен в `unica.apply`.

```json
{
  "jsonrpc": "2.0",
  "id": 2,
  "method": "tools/call",
  "params": {
    "name": "unica.apply",
    "arguments": {
      "executionToken": "<data.executionToken из плана>"
    }
  }
}
```

При `data.mode: "published"` открой `changed[0].at` через `unica.view` и вызови `unica.check {}`. Если потерян ответ исполнителя, повтори тот же токен в текущем демоне. План создаёт исходники в выбранном наборе. Настройки проекта и ИБ сохраняются.

Появятся `Configuration.xml`, `Languages/Русский.xml` и `Ext/ClientApplicationInterface.xml`. Добавлять объекты можно по [meta-add](../meta-add/SKILL.md), править корень по [cf-edit](../cf-edit/SKILL.md). [Спецификация формата](../../references/specs/1c-configuration-spec.md)
