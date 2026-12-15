---
name: epf-init
description: Создать внешнюю обработку 1С в объявленном пустом наборе Designer 2.20. При необходимости добавь управляемую форму отдельным планом.
argument-hint: <Имя> <Набор> [<Форма>]
---

# Создание внешней обработки EPF

## MCP routing

1. Вызови `unica.view {}`, чтобы найти объявленный набор `DESIGNER` типа `EXTERNAL_DATA_PROCESSORS` и его путь. Для нового набора заранее подготовь [настройки проекта](../../references/tooling/v8project.md) и существующий пустой каталог. В мастере Designer это делает сам Designer.
2. Открой `unica.view {at: "processor:ExternalDataProcessor.Can.external.create"}` и возьми схему аргументов. Указанный в примере набор замени именем из проекта.
3. Подготовь план `unica.apply` и проверь его по `unica.diff` с выданным токеном. `external.create` создаёт пустой дескриптор обработки.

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

## Управляемая форма

Если нужна форма, после публикации открой `processor:ExternalDataProcessor.ИмпортТоваров.Can.form.add`.
В наборе Designer 2.20 подготовь и проверь второй план `unica.apply` с такими аргументами.

```json
{
  "at": "processor:ExternalDataProcessor.ИмпортТоваров",
  "ops": [{"op": "form.add", "args": {"items": [{"name": "ОсновнаяФорма", "type": "ObjectForm"}]}}]
}
```

Опубликуй форму по токену второго плана. `form.add` регистрирует форму и создаёт
её дескриптор, тело и модуль. Пустой `DefaultForm` получает адрес первой формы.
Открой форму через `unica.view` по адресу
`processor:ExternalDataProcessor.ИмпортТоваров.Form.ОсновнаяФорма` и проверь её
через `unica.check` по тому же адресу. Устройство файлов описано в
[спецификации EPF](../../references/specs/1c-epf-spec.md).

## Изменение существующего объекта

Открой нужный узел обработки через `unica.view`. В его `Can` выбери операцию и прочитай схему аргументов. Для правки BSL выбери модуль объекта или конкретной формы и используй [code-patch](../code-patch/SKILL.md). Получи план через `unica.apply`, проверь изменения в `unica.diff` и исполни план по его `executionToken`. Вызови `unica.check` по адресу изменённого объекта.

## Сборка

По отдельному запросу используй `unica.run` с `op: "make"`, `args.sourceSet: "processor"` и относительным `args.output` с расширением `.epf`. В наборе нужен один внешний объект, в проекте — объявленная основная конфигурация. Проверь схему в словаре `unica.run {}`, затем вызови `make` с `dryRun: true` и с `dryRun: false`.
