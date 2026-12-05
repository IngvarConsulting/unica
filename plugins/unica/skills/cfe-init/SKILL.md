---
name: cfe-init
description: Создать пустое расширение для выбранной конфигурации в том же формате Designer.
argument-hint: <Имя> <Набор>
---

# Создание расширения конфигурации 1С

## MCP routing

1. Вызови `unica.view {}`, чтобы найти объявленный набор `DESIGNER` типа `EXTENSION` и его путь. Для нового набора заранее подготовь [настройки проекта](../../references/tooling/v8project.md) и существующий пустой каталог. В мастере Designer это делает сам Designer.
2. Открой `unica.view {at: "addon:Configuration.Can.extension.create"}` и возьми схему аргументов. Указанный в примере набор замени именем из проекта.
3. Подготовь план `unica.apply` и проверь его по `unica.diff` с выданным токеном.

Выбери существующую конфигурацию Designer в записываемом формате и укажи её квалифицированный адрес в `parent`. Unica создаст расширение в том же формате. По умолчанию `namePrefix` получается из имени с подчёркиванием, назначение — `Customization`. Словарь допускает `Patch`, `Customization` и `AddOn`.

```json
{
  "jsonrpc": "2.0",
  "id": 1,
  "method": "tools/call",
  "params": {
    "name": "unica.apply",
    "arguments": {
      "at": "addon:Configuration",
      "ops": [
        {
          "op": "extension.create",
          "args": {
            "values": {
              "name": "Доработка",
              "parent": "main:Configuration"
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

Появятся `Configuration.xml` и дескриптор заимствованного языка. Для заимствования объектов используй [cfe-borrow](../cfe-borrow/SKILL.md). Установку в ИБ выполняй отдельной командой по запросу пользователя. [Спецификация формата](../../references/specs/1c-extension-spec.md)

## Импорт существующего CFE

1. Помести `.cfe` в проект и подготовь отдельный пустой каталог для объявленного набора `EXTENSION`. Открой `unica.view {at: "addon:Configuration.Can.extension.import"}`.
2. Передай в `unica.apply` относительный путь с разделителями `/` и адрес родительской конфигурации. Профиль платформы должен выгружать тот же формат Designer XML, что у родителя.

   ```json
   {
     "at": "addon:Configuration",
     "ops": [{
       "op": "extension.import",
       "args": {"values": {"input": "imports/Delivery.cfe", "parent": "main:Configuration"}}
     }]
   }
   ```

3. Проверь имя, UUID, версию и формат в `data.extensionImport` и файлы через `unica.diff` с `executionToken`. Имя и версия берутся из дескриптора CFE. Версия имеет значение `null`, если её нет в дескрипторе.
4. Передай тот же токен в `unica.apply`. Если после предпросмотра изменился CFE, подготовь новый план. После `data.mode: "published"` открой `changed[0].at`.
