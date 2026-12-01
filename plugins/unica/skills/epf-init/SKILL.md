---
name: epf-init
description: Создать внешнюю обработку 1С в объявленном пустом наборе Designer 2.20. Можно сразу добавить первую управляемую форму.
argument-hint: <Имя> <Набор> [<Форма>]
---

# Создание внешней обработки EPF

## MCP routing

1. Вызови `unica.view {}`, чтобы найти объявленный набор `DESIGNER` типа `EXTERNAL_DATA_PROCESSORS` и его путь. Для нового набора заранее подготовь [настройки проекта](../../references/tooling/v8project.md) и существующий пустой каталог. В мастере Designer это делает сам Designer.
2. Открой `unica.view {at: "processor:ExternalDataProcessor.Can.external.create"}` и возьми схему аргументов. Указанный в примере набор замени именем из проекта.
3. Подготовь план `unica.apply` и проверь его по `unica.diff` с выданным токеном. Передай `formName`, если нужна первая управляемая форма. Для одного дескриптора опусти это поле.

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
              "formatVersion": "2.20",
              "formName": "ОсновнаяФорма"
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

С `formName` план регистрирует новую форму как основную и создаёт её дескриптор,
тело, модуль формы и модуль объекта. Открой форму через `unica.view` по адресу
`processor:ExternalDataProcessor.ИмпортТоваров.Form.ОсновнаяФорма` и проверь её
через `unica.check` по тому же адресу. Устройство файлов описано в
[спецификации EPF](../../references/specs/1c-epf-spec.md).

По отдельному запросу используй `unica.run` с `op: "make"`, `args.sourceSet: "processor"` и относительным `args.output` с расширением `.epf`. В наборе нужен один внешний объект, в проекте — объявленная основная конфигурация. Проверь схему в словаре `unica.run {}`, затем вызови `make` с `dryRun: true` и с `dryRun: false`.
