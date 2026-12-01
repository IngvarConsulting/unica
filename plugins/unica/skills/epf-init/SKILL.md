---
name: epf-init
description: Создать пустую внешнюю обработку 1С вне конфигурации. Используй при создании нового набора исходников Designer 2.20
argument-hint: <Имя> <Набор>
---

# Создание внешней обработки EPF

## MCP routing

1. Вызови `unica.view {}`, чтобы найти объявленный набор `DESIGNER` типа `EXTERNAL_DATA_PROCESSORS` и его путь. Для нового набора заранее подготовь [настройки проекта](../../references/tooling/v8project.md) и существующий пустой каталог. В мастере Designer это делает сам Designer.
2. Открой `unica.view {at: "processor:ExternalDataProcessor.Can.external.create"}` и возьми схему аргументов. Указанный в примере набор замени именем из проекта.
3. Подготовь план `unica.apply` и проверь его по `unica.diff` с выданным токеном.

```json
{
  "jsonrpc": "2.0",
  "id": 1,
  "method": "tools/call",
  "params": {
    "name": "unica.apply",
    "arguments": {
      "at": "processor:ExternalDataProcessor",
      "ops": [
        {
          "op": "external.create",
          "args": {
            "values": {
              "name": "ИмпортТоваров",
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

## Файлы и сборка

В пустом наборе появляется `ИмпортТоваров.xml`. По запросу добавь модуль объекта
`ИмпортТоваров/Ext/ObjectModule.bsl`. Для первой управляемой формы создай
`ИмпортТоваров/Forms/<Форма>.xml`, `Forms/<Форма>/Ext/Form.xml` относительно
каталога объекта и, если нужен код формы, `Forms/<Форма>/Ext/Form/Module.bsl`.
Добавь имя в `ChildObjects/Form` дескриптора и заполни `DefaultForm`, если
форма должна открываться по умолчанию. Форматы файлов, связи и пример
пустой формы описаны в [спецификации EPF](../../references/specs/1c-epf-spec.md).
После добавления проверь набор через `unica.check` и открой форму через `unica.view`.

По отдельному запросу используй `unica.run` с `op: "make"`, `args.sourceSet: "processor"` и относительным `args.output` с расширением `.epf`. В наборе нужен один внешний объект, в проекте — объявленная основная конфигурация. Проверь схему в словаре `unica.run {}`, затем вызови `make` с `dryRun: true` и с `dryRun: false`.
