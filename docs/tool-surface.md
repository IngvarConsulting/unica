# Ведомость публичной поверхности инструментов

Порождается `scripts/ci/generate-tool-surface.py` из `tools/list` собранного бинаря. Руками правится только [`tool-surface-review.json`](../tests/fixtures/v013/tool-surface-review.json): контракт результата и сценарии. Имена, описания и аргументы принадлежат реестру v0.13 в `crates/unica-application/src/application/v13/tool_catalog.rs`; здесь они лишь показаны рядом.

Колонка «Результат сейчас» — наблюдение ревью, а не машинный факт: страж проверяет полноту охвата и совпадение аргументов с реестром, но не читает поведение обработчика.

## Итог

- Инструментов: **12**
- Отвечают типизированным `data`: **12**
- Типизированы частично: часть результата всё ещё текст: **0**
- Отвечают снимком задания в `job`: **0**
- Отвечают прозой в `stdout`: **0**

- В границах типизации: **12**
- Вне границ: снимается отдельной фичей (`*.validate`, `*.compile`, `*.decompile`): **0**
- Вне границ: семейство runtime и build изучается отдельно: **0**
- Осталось перевести на типизированный `data` в границах работы: **0**
- Публикуют больше 20 аргументов из общего списка: **0**

## apply

### `unica.apply`

Plan typed edits with at and ops without writing; execute that saved plan with executionToken alone. Use data.executionToken from the successful plan response.

| Аргумент | Тип | Обяз. | Описание |
| --- | --- | --- | --- |
| `at` | string | по ветви | Qualified logical address: <sourceSet>:<Kind>[.<Name>...]. Omit only for workspace bootstrap where allowed. |
| `executionToken` | string | по ветви | data.executionToken returned by a successful plan; executes that saved plan without resending at or ops. |
| `ops` | array | по ветви | Ordered operations advertised by the target node's can data. |

**Результат сейчас:** `at` и `ops` возвращают план без записи и `data.executionToken`; вызов только с `executionToken` исполняет сохранённый план с точечными проверками сохранённых входов и корней. Для `props.set` и `attribute.add/set/remove` доказаны общий ordered staged planner и атомарная retained-публикация (отвечают типизированным `data`)

**Целевой контракт:** Спроектировать недостающие object/relation contracts, затем переносить остальные типизированные семейства операций

**Сценарии:**

- Изменить свойство через доказанную retained-публикацию `props.set`
- Добавить, изменить и удалить атрибут через сохранённый план и token-only исполнение
- Записать true и false в ClientOrdinaryApplication общего модуля; предпросмотр не изменяет файл, неверный тип значения и Document получают bad_value без записи
- Создать страницы формы и перенести существующие группы через item.move одним атомарным планом, сохранив идентификаторы, события и вложенные элементы

## check

### `unica.check`

Confirm workspace source-set admission, or validate one logical node: readability plus every validator its kind owns. The workspace inspection runs to its end; capacity and other fixed failures require their reported cause to be resolved. Node findings and workspace diagnostic groups are returned in stable pages; every page repeats the whole verdict.

| Аргумент | Тип | Обяз. | Описание |
| --- | --- | --- | --- |
| `at` | string | нет | Qualified logical address: <sourceSet>:<Kind>[.<Name>...]. Omit to check workspace source-set admission; null is treated as omitted. |
| `cursor` | string | нет | Continue the same check with the same limit: the same node with at, or the same workspace verdict without it; later pages read the result saved by the first page. Omit, or pass an empty string or null, for the first page. |
| `limit` | integer | нет | Maximum diagnostics in one page, from 1 to 50: node findings, or workspace diagnostic groups without at. Omit for 20; null is treated as omitted. Pages are also bounded by encoded bytes. |

**Результат сейчас:** Без `at` доказывает admission source set; если EOL-обход прерван сроком запроса и ёмкость checkpoint доступна, корневой ответ предлагает повторить `unica.check {}` с новым сроком. При исчерпании ёмкости и другой статической неполноте нужно устранить указанную причину. Корневой вердикт, `checks` и `diagnosticCount` приходят целиком на каждой странице, а группы диагностик — страницами до 20 групп по умолчанию (максимум 50) и около 64 КиБ; page.stoppedBy сообщает limit/bytes/complete, группа не режется, cursor привязан к рабочему пространству и limit и читает вердикт, сохранённый первой страницей. С `at` читает узел и запускает все валидаторы его вида (`cf`/`cfe` для корня по виду набора, `form`, `dcs`/`mxl` по `TemplateType`, `role`, `subsystem`, `interface`, `meta`, `bsl`), отдавая `status`, `validators` и диагностики страницами; узел без валидаторов отвечает читаемостью (отвечают типизированным `data`)

**Целевой контракт:** Держать таблицу вид → валидаторы закрытой и доказанной корпусом; на проводе у `check` нет аргумента выбора валидатора

**Сценарии:**

- Проверить, что рабочее пространство и его source set допущены
- Дочитать все страницы групп диагностик корневого вердикта
- Проверить один логический узел всеми валидаторами его вида и дочитать все страницы диагностик
- Проверить читаемость узла без валидаторов

## dependencies — установка компонентов

### `unica.dependencies.install`

Install selected pinned dependencies in the managed cache and return their verified versions. Discover project dependencies with unica.view.

| Аргумент | Тип | Обяз. | Описание |
| --- | --- | --- | --- |
| `components` | array | да | One or more component IDs. Unica selects each version and checksum. |
| `version` | string | нет | Exact YAxUnit release version on record in this Unica package. Only accepted with components ["yaxunit"]. Omit to install the default pinned version. |

**Результат сейчас:** Устанавливает выбранные компоненты по пинам в кэш. При долгой установке ответ даёт задание MCP или квитанцию для unica.task.result. В итоге data.components сообщает компонент, версию, путь, SHA‑256 и признак использования кэша. Состояние Vanessa и YAxUnit и точный вызов для установки доступны в data.dependencies и next ответа unica.view без аргументов. (отвечают типизированным `data`)

**Целевой контракт:** достигнут

**Сценарии:**

- Установить Vanessa Automation и YAxUnit одним заданием
- Повторно получить уже проверенные файлы из кэша
- Получить точное действие установки при отсутствии поставляемого движка

## diff

### `unica.diff`

Compare readable logical nodes, or read exact source changes from a saved apply plan before execution.

| Аргумент | Тип | Обяз. | Описание |
| --- | --- | --- | --- |
| `cursor` | string | нет | Continue the same saved plan with the same limit. |
| `executionToken` | string | по ветви | Token from apply planning; reads stored before/after bytes without executing. |
| `left` | string | по ветви | Qualified logical address of the left node. |
| `limit` | integer | нет | Maximum saved source chunks; default 20. Pages are also bounded by encoded bytes. |
| `right` | string | по ветви | Qualified logical address of the right node. |

**Результат сейчас:** Сравнивает два узла одного логического вида и возвращает bounded JSON changes без общей ревизии исходников и без вычисляемого словаря `can`; сравнение сужается адресами узлов, фильтра нет. Усечённый ответ (`truncated: true`) выдаёт cursor: продолжение привязано к обоим адресам, limit и рабочему пространству и читает пару, сохранённую первой страницей. Страница сравнения left/right — до 20 изменений по умолчанию (максимум 50) и около 64 КиБ; page.stoppedBy сообщает limit/bytes/complete, изменение не режется, а одно изменение больше предела ответа даёт result_too_large. Альтернатива executionToken читает точные сохранённые диапазоны before/after с контекстом до исполнения плана; страницы по умолчанию содержат до 20 chunks (максимум 50), также ограничены размером; page.stoppedBy сообщает limit/bytes/complete, cursor привязан к плану и limit. Входы плана проверяются без записи. Каждый chunk явно задаёт pathEncoding: utf8 для текста компонентов с /, base64-unix-bytes для точных native Unix bytes или base64-utf16le для точных Windows UTF-16LE units; группировка — (pathEncoding, path, side), кодировка пути независима от encoding содержимого. (отвечают типизированным `data`)

**Целевой контракт:** Добавить предметные diff-проекции

**Сценарии:**

- Сравнить две логические проекции одного вида
- Доказать равенство узлов без чтения физических файлов
- Проверить точные исходники сохранённого плана по страницам перед исполнением

## docs

### `unica.docs`

Search bundled Unica and safe 1C documentation by topic, or open a document locator. Search hits and long document text use pages; each search source reports whether its retrieved window is complete.

| Аргумент | Тип | Обяз. | Описание |
| --- | --- | --- | --- |
| `cursor` | string | нет | Continue the same documentation search or long document. A document cursor checks its complete text and metadata for changes; concatenate document.text fragments in page order. |
| `limit` | integer | нет | Maximum hits per search page or text fragments per long document page, from 1 to 50. A text fragment is one line or at most 16 KiB of a longer line; short documents still arrive whole. |
| `query` | string | да | Documentation question, search phrase, or an exact documentId returned by this tool. Platform-help locators include the installation build: `platform-syntax-help:<platform-build>:<corpus>:<path>`. |
| `source` | string | нет | Optional documented source kind, not a provider identity. |

**Результат сейчас:** Отвечает до допуска рабочей области; поиск по platform-help и development-standard возвращает страницы `data.sections` с `searchComplete` для каждой секции и всего ответа. В пределах бюджета страницы совпадения чередуются между корпусами; курсор сверяет полный полученный ответ. Локальные поставщики перечисляют все совпадения; адаптер v8std дочитывает страницы по курсору поставщика, а прежний сервер без курсора оставляет заполненное окно из 50 результатов явно неполным. `page.stoppedBy: complete` означает конец полученного окна, а не обязательно всего поиска. Локатор открывает короткий документ целиком, а длинный текст — точными страницами с byte range и курсором, связанным с полным документом. configuration-documentation отвечает `unsupported_source` до actor-safe reader. Явный diagnostic-rule находит один точный код в локальном снимке закреплённой версии BSL-анализатора и открывает исходную страницу без сети; неизвестный код не доказывает отсутствие правила. Открытая страница справки платформы несёт разобранную статью `document.article` рядом с сырым `text`: вид статьи задаёт набор полей, пустое поле и неразобранный раздел (`null` плюс причина и сырой текст в `unparsed`) различимы, ссылки статьи приходят локаторами того же корпуса, а `document.schemaVersion` называет версию схемы формата. (отвечают типизированным `data`)

**Целевой контракт:** Добавить actor-owned nofollow/cancellation reader для документации конфигурации, выбор locale и version

**Сценарии:**

- Искать по справке платформы или стандартам
- Получить typed unsupported для документации конфигурации без обхода actor boundary
- Спросить справку из каталога, который ещё не рабочая область
- Открыть статью справки платформы полями и пройти по её ссылкам

## resolve

### `unica.resolve`

Bridge between a logical address and the source layout, in both directions. Use it when paths arrived from outside Unica - host grep hits, a diff, a build log, a stack trace - or when a file has to be opened outside Unica: `paths` turns many of them into addresses in one call. To find an object by name use search; to read it use view.

| Аргумент | Тип | Обяз. | Описание |
| --- | --- | --- | --- |
| `at` | string | нет | Qualified logical address whose source location is needed. |
| `path` | string | нет | Path to a source file, object directory or undeclared source set inside the workspace. For a source set candidate, pass the returned data.at to view. |
| `paths` | array | нет | Batch of paths, each optionally `path:line` with a 1-based file line as `grep -n` prints it. Answers `data.items` in input order with `at` and `kind`; with a line, `line` is `inMethod` (`at` is the method holding it), `outsideMethod` (`at` is the module) or `notLineBased` (a tree file; `at` is its object). A failed item carries `code` and `message` instead; the others still resolve. |

**Результат сейчас:** `resolve(path)` для каталога-кандидата возвращает адрес для `view(at)`. `data` несёт один предмет: `at`, `kind`, `path` и закрытый признак `lines`; ответ точный либо `not_found` и не несёт `rev`. Пакет `paths` отвечает `data.items` по позиции входа: `at` и `kind`, у элемента со строкой — закрытый признак `line` (`inMethod`, `outsideMethod`, `notLineBased`); отказ элемента — его `code` и `message` на его позиции (отвечают типизированным `data`)

**Целевой контракт:** Держать путь в одном редком инструменте: в частом ответе он звал бы читать файл мимо адреса

**Сценарии:**

- Узнать, какому объекту принадлежит путь, пришедший из диффа, лога сборки или трассы
- Перевести совпадения поиска средствами хоста (`путь:строка`) в адреса методов одним вызовом
- Получить путь к файлу или каталогу объекта, чтобы прочитать или починить его вне Unica
- Узнать файл и диапазон строк метода, когда его открывают вне Unica

## run

### `unica.run`

List canonical runtime operations and their invocation contract, or preview/execute one listed operation.

| Аргумент | Тип | Обяз. | Описание |
| --- | --- | --- | --- |
| `args` | object | нет | Typed arguments for the selected operation. |
| `dryRun` | boolean | нет | Required by previewApply operations: true returns a non-mutating preview; false executes with the current arguments without requiring a prior preview. |
| `infobase` | string | нет | Named infobase; defaults to origin. The pinned runner adapter supports only origin. |
| `op` | string | нет | Runner 1.0 operation name; omit to list the target dictionary and adapter support. |

**Результат сейчас:** Словарь `run {}` публикует доступные операции. `extension.check` проверяет внешний каталог расширения с явно выбранным корнем основной конфигурации до подключения. `args.input` принимает абсолютный путь или путь относительно рабочей области вне корней исходников. `args.base` принимает адрес `<набор>:Configuration`. Команда возвращает `data.status` и при отказе пары указывает `data.field`. Для подготовки отладки Designer ищет строку debug-server.start с contractVersion: 2. Поддерживающий её комплект также публикует debug-server.stop для освобождения собственной аренды. У launch для тонкого клиента interactiveLogin: true оставляет выбор пользователя платформе, в том числе при отладке. Словарь включает infobase.check для проверки входа в выбранную базу, web.publish для подготовки HTTP-отладки и launch для открытия браузера. Ещё три операции целевого каталога — upload, apply и reset — в словарь не входят, их вызов отвечает `unsupported_operation` (разрыв #1246): закреплённый раннер умеет push --no-apply, apply и reset, но адаптер их ещё не исполняет, а upload раннера применяет конфигурацию БД; исходники идут через push, который применяет конфигурацию БД. Плановые операции требуют явный boolean dryRun: true показывает план, false исполняет без предварительного preview. run не принимает ifRev и не выдаёт rev. push перед загрузкой набора сверяет поколение базы и отказывает, если база ушла вперёд или памяти о ней нет; force:true перезаписывает базу без сверки. Изменённый набор push узнаёт по содержимому файлов, а не по времени изменения: восстановленная копия со старым временем грузится. push, которому нечего грузить, применяет загрузку, оставленную прежним push непринятой, и называет это в changed. Без force или при force:false раннер выбирает частичную или полную выгрузку. pull с force:true полностью заменяет набор исходников, включая незафиксированные правки и неотслеживаемые файлы. Unica не сохраняет копию прежних исходников. С пустыми аргументами infobase.create создаёт файловую базу с основной конфигурацией проекта. Первый push загружает её набор, если он изменился, и полностью загружает остальные. Базу в кластере операция создаёт пустой, и первый push загружает все наборы. Для новой файловой базы можно передать empty: true либо относительный путь input к CF или DT. Эти формы обходятся без набора исходников, сохраняют входной файл и отказывают, если база уже существует. Три исполнимые операции ограничены и публикуют поддержанную схему и отсутствующие гарантии. test.yaxunit показывает выбранную базу, расширение и отбор или запускает тесты на уже загруженной версии кода. Для обновления базы отдельно выполните push. При падении тестов в ответе остаётся JUnit. Работающая задача отдаёт подтверждённый этап через unica.task.result. (отвечают типизированным `data`)

**Целевой контракт:** Ограничены три операции разработки; upload, apply и reset вернутся, когда адаптер станет исполнять push --no-apply, apply и reset раннера (#1246). Адаптер 1.0 расширяет те же имена контролем поколений и синхронизацией; текущий dryRun не фиксирует состояние базы или исходников между вызовами.

**Сценарии:**

- Получить машинно-читаемый словарь допустимых runtime намерений
- Проверить внешний каталог расширения с выбранной основной конфигурацией до подключения
- Предпросмотреть и выгрузить main CF, extension CFE или полный DT из существующей ИБ
- Различить сборку артефакта, экспорт конфигурации и полный снимок ИБ без выбора platform provider моделью

## search

### `unica.search`

Search BSL module text, metadata names and synonyms, or references to a metadata object. Optionally under one logical subtree. Results use pages; `symbol` and `semantic` report whether their finite search window is complete. Names report descriptor-read coverage separately from approximate name matching.

| Аргумент | Тип | Обяз. | Описание |
| --- | --- | --- | --- |
| `at` | string | по условию | Qualified address of a named top-level metadata object for the references corpus. |
| `corpus` | string | нет | Where to search: `text` matches BSL module content and answers scope, line, column, snippet and the proven module address at; a hit without one carries unaddressed and fileId instead; `names` matches metadata names and synonyms and answers at, kind and title; `references` uses at and answers the referrer address, search area and property or line. Defaults to `text`. |
| `cursor` | string | нет | Continue a previous search page. Bound to the question, source sets and page limit. Text search reads live sources; indexed providers report freshness and the build generation when known. |
| `ignoreCase` | boolean | нет | Literal search without a role: ignore letter case. Omit to match case. |
| `kind` | string | нет | `names` corpus only: narrow the search to one logical node kind. |
| `limit` | integer | нет | Maximum matches per page, from 1 to 50. `symbol` and `semantic` may stop after their first 200 retrieved matches and mark the search incomplete. |
| `match` | string | нет | For names: match a case-insensitive substring of the metadata name only. |
| `query` | string | нет | Literal BSL text, symbol, or metadata name to search for. |
| `regex` | boolean | нет | Literal search without a role: match a regular expression instead of the literal text. |
| `role` | string | нет | `text` corpus only: which provider answers. `symbol` uses the symbol index, `semantic` matches by meaning. Omit for the literal search, which pages to the last match; its first page adds `data.totals`, the exact matches and files by kind and the leading modules. |
| `scope` | string | нет | logical subtree address |

**Результат сейчас:** Локальный поиск по BSL и именам и поиск через поставщика возвращают `data.matches`, `page.stoppedBy` и, пока есть следующие полученные совпадения, `cursor`. Текстовый поиск без роли буквальный (литерал, `regex`, `ignoreCase`), принимает корень, ветвь, владельца или один модуль и сообщает `dataFreshness: unknown`, `pageConsistency: live`. Его первая страница несёт `data.totals` — точный объём всей области: совпадения и файлы, раскладку по видам объектов и модули-лидеры с адресами; курсор продолжает выдачу до последнего совпадения с места остановки, продолжение может закончиться по времени (`page.stoppedBy: deadline`), а изменение выданных совпадений в файле продолжения даёт `stale_cursor`. Курсоры имён и ранжирующих ролей повторно собирают ответ и проверяют его отпечаток; изменение такого ответа даёт `stale_cursor`. Ответы поставщика с индексом сообщают поколение сборки и неизвестную актуальность относительно исходников, включая пустой результат. Ответы bsl-analyzer также помечают актуальность как неизвестную; поколение его собственного индекса Unica не определяет. Общая ревизия дерева не вычисляется. Роли `symbol` и `semantic` запрашивают до 200 совпадений, но внутренние пределы поставщика могут остановить поиск раньше. Последняя страница полученного окна имеет `page.stoppedBy: complete`; при достижении квоты секция сохраняет `searchComplete: false`, `status: limitReached` и нижнюю оценку числа совпадений; при потере результата статус становится `partial`. При 200 полученных совпадениях ответ рекомендует уточнить запрос. (отвечают типизированным `data`)

**Целевой контракт:** достигнут

**Сценарии:**

- Найти буквальное вхождение в BSL внутри source set
- Ограничить поиск логическим корнем конфигурации

## task

### `unica.task.cancel`

Idempotently request cancellation and return the current durable Task state without re-running the subject tool.

| Аргумент | Тип | Обяз. | Описание |
| --- | --- | --- | --- |
| `taskId` | string | да | Opaque Task identifier returned by Unica |

**Результат сейчас:** Идемпотентно запрашивает отмену и возвращает текущее durable состояние Task (отвечают типизированным `data`)

**Целевой контракт:** достигнут

**Сценарии:**

- Запросить отмену задания по квитанции в профиле без Tasks

### `unica.task.get`

Read the current durable Task state immediately without waiting or re-running the subject tool.

| Аргумент | Тип | Обяз. | Описание |
| --- | --- | --- | --- |
| `taskId` | string | да | Opaque Task identifier returned by Unica |

**Результат сейчас:** Возвращает текущий durable Task state без повторного исполнения предметного вызова (отвечают типизированным `data`)

**Целевой контракт:** достигнут

**Сценарии:**

- Прочитать состояние того же задания после переподключения без Tasks

### `unica.task.result`

Wait for a Task result for a bounded interval; returns the canonical result or a new working receipt without re-running the subject tool.

| Аргумент | Тип | Обяз. | Описание |
| --- | --- | --- | --- |
| `taskId` | string | да | Opaque Task identifier returned by Unica |
| `waitMs` | integer | нет | Bounded wait in milliseconds; defaults to 7000 |

**Результат сейчас:** Ждёт не более 7000 мс и возвращает terminal result либо новый working receipt без повторного исполнения (отвечают типизированным `data`)

**Целевой контракт:** достигнут

**Сценарии:**

- Получить сохранённый результат долгого вызова без Tasks по исходному taskId

## view

### `unica.view`

Inspect the workspace with no arguments, or read one logical 1C node by address. Open the Configuration.Overview branch for registrations by nonempty kind and graph totals for props.graph.sourceSets. Overview accepts limit, offset or cursor. Collection pages report data.offset and data.total. Root metadata collections keep Configuration.xml registration order. For example, main:Catalog lists catalogs. Each row gives its address (at), kind and name (title). props.synonym is the optional localized name; props.children counts explicitly declared children of all kinds. Zero means none declared; a missing count is unknown. Open the row's at, then the Form branch's returned at to list its forms. For a clipped synonym, follow the address in limits. offset and from start a fresh question; cursor continues its immutable snapshot.

| Аргумент | Тип | Обяз. | Описание |
| --- | --- | --- | --- |
| `at` | string | нет | <sourceSet>:<Kind>[.<Name>...]. Omit for workspace. A resolve source set candidate gives its kind and paged inventory. Pick an operation from can and append .Can.<op> for its arguments. |
| `cursor` | string | нет | Next page with the same at and limit. Stop if no cursor. |
| `drafts` | array | нет | Module or method Relations or ChangeControl. Override all edited modules for this query on page one. Omit with cursor. |
| `edit` | object | нет | Method ChangeControl with extension draft. Return marked body without saving. |
| `from` | string | нет | First registered name with this prefix, ignoring Unicode case and synonyms. Excludes offset and cursor. No match gives an empty page with data.offset=data.total. |
| `limit` | integer | нет | With at only. Page limit 1–50 items (default 20). Size may end pages early without splitting items. Root metadata lists target 8 KiB, others 64 KiB. |
| `offset` | integer | нет | Jump to a zero-based index. Excludes from and cursor. Past the end, the page is empty with data.offset=data.total. |

**Результат сейчас:** По адресу `Configuration.Overview` раздел `props.metadata` показывает регистрации, `items` перечисляет непустые виды, а `props.graph` сообщает состояние графа и доступные агрегаты для названных наборов. По адресу кандидата `data.kind` сообщает вид, `data.total` — число объектов и `data.objects` — их виды и имена на странице. Продолжение использует тот же адрес и курсор. Без аргументов `data` описывает workspace, `v8project.yaml`, source sets, infobase target, readiness и только релевантный setup; infobase-only workspace получает точные preview-продолжения CF и DT; обычная адресная коллекция `view` возвращает до 20 элементов по умолчанию (максимум 50) с целевым размером страницы 64 КиБ; неделимый элемент возвращается целиком до технического предела результата; `Body` модуля и `Method.<имя>.Body` BSL — не коллекция: ответ без `structuredContent` несёт конверт JSON и исходный текст в бюджете ответа клиента (по умолчанию 16 КиБ, у известных хостов — измеренный) отдельным текстовым блоком, больший текст отказывает `result_too_large` с `next` на `Region` и `Method` модуля; `page.stoppedBy` называет `limit`, `bytes` или `complete`, курсор продолжает сохранённый снимок; ветвь графа вызовов сохраняет полученные связи для продолжения; с квалифицированным `at` узел содержит `props`/`branches`/`items` и словарь операций `can`, а адрес `<узел>.Can.<op>` отдаёт контракт аргументов одной операции (отвечают типизированным `data`)

**Целевой контракт:** Расширять проекции новыми адресуемыми узлами, не возвращая физические пути

**Сценарии:**

- Обнаружить workspace и получить точный рецепт v8project.yaml до source admission
- Распознать существующую ИБ без исходников и предложить preview выгрузки CF или DT
- Оценить состав конфигурации и масштаб графа кода через Configuration.Overview
- Прочитать конфигурацию или объект метаданных по квалифицированному адресу
- Прочитать ClientOrdinaryApplication в props.commonModule.clientOrdinaryApplication общего модуля после применения true и false через unica.apply
- Получить наблюдаемую структуру узла без вычисления ревизии дерева исходников
