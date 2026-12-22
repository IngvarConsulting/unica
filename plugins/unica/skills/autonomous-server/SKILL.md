---
name: autonomous-server
description: "Запуск, статус, перезапуск и остановка автономного сервера 1С для существующей файловой базы. Используй когда нужно развернуть или проанализировать локальный автономный контур для отладки HTTP-сервисов и веб-клиента, проверить URL, запуск клиента, изоляцию и диагностические артефакты. Не используй для обычной веб-публикации."
---

# Autonomous Server

## MCP routing

- Preferred path: use MCP `unica` tools `unica.view {}`, `unica.run`, `unica.view` on the object node, `unica.search`, and `unica.check`.
- Runtime идёт через `unica.run`: вызов без `op` отдаёт словарь операций и
контракт каждой — `argsSchema`, `execution`, `previewRequired`,
`dryRunRequired`. Контракт вызова бери оттуда, а не из этого текста;
используй опубликованную `argsSchema`; при `support.state: limited`
разрешено только подмножество `support.supportedArgs`. Недоступной операции
в словаре нет. Для плановой операции сначала проверь результат
`dryRun: true`, затем исполняй запрос с `dryRun: false`. Preview
не фиксирует входы между вызовами. Не обходи контракт прямым runner-ом.
- Do not call internal runtime, server, analyzer, or package adapters directly. They are hidden behind MCP `unica`.

## Workflow

1. Запроси `unica.view {}` и `unica.check {}`. Сверь проект и базу. Для HTTP-сервиса найди обработчик через `unica.view` и `unica.search`.
2. В `unica.run {}` проверь наличие нужной операции `standalone.*`. Если её нет, сообщи, что нужна сборка Unica с совместимым раннером. Не меняй настройки и не запускай другой клиент.
3. Для существующей ИБ используй [управляемую цель origin](../../references/use-cases/autonomous-server-debug.md). Переход на неё согласуй с пользователем. Создание, восстановление и загрузка исходников для запуска не нужны.
4. Запроси `standalone.status` без `dryRun`. При `foreign` оставь процесс владельцу. При `starting` проверь статус позже. Если сервер остановлен, выполни предпросмотр `standalone.start`, затем запусти его. Для обычного веб-клиента отладка не требуется.
5. Если пришла задача, сохрани `taskId` и получи результат через `unica.task.result`. После переподключения прочитай результат по тому же идентификатору и проверь статус. Повторять операцию для получения ответа не нужно.
6. При `httpReady: true` открой `data.url` во встроенном браузере или передай адрес выбранному пользователем средству проверки (external browser-testing tool). Сверь название приложения и данные после входа. При `httpReady: false` прочитай `diagnostic` и повторно проверь статус. Поле `ready` относится к прямому шлюзу.
7. Для смены режима используй `standalone.restart` с `args.debug`. Бери новый URL из результата. Завершай свой процесс через `standalone.stop` и проверь статус. Остановка и перезапуск прерывают сеансы.

## Diagnostics

- Read `../../references/platform/runtime-diagnostics.md` before explaining startup, HTTP-service, web-client, or process-level failures.
- Preserve launch command/result, platform version, infobase path, port, URL, client mode, source-set, process id, session id, and temporary artifact paths.
- For HTTP-service debugging, map URL path to metadata and handler module before interpreting the error.
- For web-client debugging, separate server startup, authentication, UI load, client script failure, and business error.
- On macOS, the direct gateway can listen on all network interfaces even with a loopback web URL. Check network exposure before starting a test base.

## Boundaries

- This skill is for local autonomous debugging, not for production deployment.
- Do not create a legacy web server deployment skill surface. If a task requires a missing runtime operation, report it as a Unica MCP contract gap.
- Keep credentials out of versioned files and final output.

## Запуск в системном браузере

Если пользователь явно выбрал системный браузер для уже настроенной публикации,
проверь план запуска веб-клиента. Для встроенного браузера используй адрес из
`standalone.status` и пропусти `launch`.

```json
{
  "jsonrpc": "2.0",
  "method": "tools/call",
  "params": {
    "name": "unica.run",
    "arguments": {
      "op": "launch",
      "dryRun": true,
      "args": {"clientMode": "web"}
    }
  }
}
```
