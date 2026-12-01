---
name: erf-init
description: Создать пустой внешний отчёт 1С вне конфигурации. Используй при создании нового набора исходников Designer 2.20
argument-hint: <Имя> <Набор>
---

# Создание внешнего отчёта ERF

## MCP routing

1. Вызови `unica.view {}`, чтобы найти объявленный набор `DESIGNER` типа `EXTERNAL_REPORTS` и его путь. Для нового набора заранее подготовь [настройки проекта](../../references/tooling/v8project.md) и существующий пустой каталог. В мастере Designer это делает сам Designer.
2. Открой `unica.view {at: "report:ExternalReport.Can.external.create"}` и возьми схему аргументов. Указанный в примере набор замени именем из проекта.
3. Подготовь план `unica.apply` и проверь его по `unica.diff` с выданным токеном.

```json
{
  "jsonrpc": "2.0",
  "id": 1,
  "method": "tools/call",
  "params": {
    "name": "unica.apply",
    "arguments": {
      "at": "report:ExternalReport",
      "ops": [
        {
          "op": "external.create",
          "args": {
            "values": {
              "name": "Остатки",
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

В пустом наборе появляется `Остатки.xml`. По запросу добавь модуль объекта
`Остатки/Ext/ObjectModule.bsl`. Для первой управляемой формы создай
`Остатки/Forms/<Форма>.xml`, `Forms/<Форма>/Ext/Form.xml` относительно
каталога объекта и, если нужен код формы, `Forms/<Форма>/Ext/Form/Module.bsl`.
Зарегистрируй форму в `ChildObjects/Form` и при необходимости заполни ссылку
по её назначению. Форматы файлов и свойства разных форм отчёта приведены в
[спецификации ERF](../../references/specs/1c-erf-spec.md).
После добавления проверь набор через `unica.check` и открой форму через `unica.view`.

По отдельному запросу используй `unica.run` с `op: "make"`, `args.sourceSet: "report"` и относительным `args.output` с расширением `.erf`. В наборе нужен один внешний объект, в проекте — объявленная основная конфигурация. Проверь схему в словаре `unica.run {}`, затем вызови `make` с `dryRun: true` и с `dryRun: false`.
