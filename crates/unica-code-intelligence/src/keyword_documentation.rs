use unica_source_contract::ScriptVariant;

pub(super) fn documentation(
    spelling: &str,
    language: Option<ScriptVariant>,
) -> Option<(&'static str, &'static str)> {
    let spelling = spelling.to_lowercase();
    let (ru, en) = match spelling.as_str() {
        "возврат" | "return" => (
            (
                "Возврат [Выражение]",
                "Завершает выполнение метода и возвращает значение из функции.",
            ),
            (
                "Return [Expression]",
                "Exits the method and returns a value from a function.",
            ),
        ),
        "если" | "if" => (
            (
                "Если Условие Тогда",
                "Выполняет ветвь, если условие истинно.",
            ),
            (
                "If Condition Then",
                "Runs the branch if the condition is true.",
            ),
        ),
        "иначеесли" | "elsif" => (
            (
                "ИначеЕсли Условие Тогда",
                "Проверяет условие, если предыдущие ветви пропущены.",
            ),
            (
                "ElsIf Condition Then",
                "Checks another condition if the previous branches were skipped.",
            ),
        ),
        "иначе" | "else" => (
            (
                "Иначе",
                "Выполняет ветвь, если все предыдущие условия ложны.",
            ),
            (
                "Else",
                "Runs the branch if all preceding conditions are false.",
            ),
        ),
        "конецесли" | "endif" => (
            ("КонецЕсли", "Закрывает условный оператор."),
            ("EndIf", "Ends the conditional statement."),
        ),
        "для" | "for" => (
            (
                "Для Счётчик = Начало По Конец Цикл\nДля Каждого Элемент Из Коллекция Цикл",
                "Повторяет блок для диапазона чисел или элементов коллекции.",
            ),
            (
                "For Counter = Start To End Do\nFor Each Item In Collection Do",
                "Repeats a block for a range of numbers or the items of a collection.",
            ),
        ),
        "пока" | "while" => (
            ("Пока Условие Цикл", "Повторяет блок, пока условие истинно."),
            (
                "While Condition Do",
                "Repeats a block while the condition is true.",
            ),
        ),
        "конеццикла" | "enddo" => (
            ("КонецЦикла", "Закрывает тело цикла."),
            ("EndDo", "Ends the loop body."),
        ),
        "прервать" | "break" => (
            ("Прервать", "Выходит из ближайшего цикла."),
            ("Break", "Exits the innermost loop."),
        ),
        "продолжить" | "continue" => (
            (
                "Продолжить",
                "Переходит к следующей итерации ближайшего цикла.",
            ),
            (
                "Continue",
                "Advances to the next iteration of the innermost loop.",
            ),
        ),
        "попытка" | "try" => (
            (
                "Попытка … Исключение … КонецПопытки",
                "Позволяет обработать исключение из защищённого блока.",
            ),
            (
                "Try … Except … EndTry",
                "Lets you handle an exception raised in the protected block.",
            ),
        ),
        "исключение" | "except" => (
            ("Исключение", "Начинает блок обработки исключения."),
            ("Except", "Starts the exception handler."),
        ),
        "конецпопытки" | "endtry" => (
            ("КонецПопытки", "Закрывает оператор обработки исключений."),
            ("EndTry", "Ends the exception-handling statement."),
        ),
        "вызватьисключение" | "raise" => (
            (
                "ВызватьИсключение [Выражение]",
                "Вызывает исключение или повторно вызывает текущее исключение обработчика.",
            ),
            (
                "Raise [Expression]",
                "Raises an exception or rethrows the exception being handled.",
            ),
        ),
        "процедура" | "procedure" => (
            (
                "Процедура Имя(Параметры) [Экспорт]",
                "Объявляет метод без возвращаемого значения.",
            ),
            (
                "Procedure Name(Parameters) [Export]",
                "Declares a method that does not return a value.",
            ),
        ),
        "функция" | "function" => (
            (
                "Функция Имя(Параметры) [Экспорт]",
                "Объявляет метод с возвращаемым значением.",
            ),
            (
                "Function Name(Parameters) [Export]",
                "Declares a method that returns a value.",
            ),
        ),
        "конецпроцедуры" | "endprocedure" => (
            ("КонецПроцедуры", "Закрывает объявление процедуры."),
            ("EndProcedure", "Ends a procedure declaration."),
        ),
        "конецфункции" | "endfunction" => (
            ("КонецФункции", "Закрывает объявление функции."),
            ("EndFunction", "Ends a function declaration."),
        ),
        "перем" | "var" => (
            ("Перем Имя", "Объявляет переменную."),
            ("Var Name", "Declares a variable."),
        ),
        "знач" | "val" => (
            ("Знач Параметр", "Передаёт параметр по значению."),
            ("Val Parameter", "Passes the parameter by value."),
        ),
        "новый" | "new" => (
            ("Новый Тип(Параметры)", "Создаёт значение указанного типа."),
            (
                "New Type(Parameters)",
                "Creates a value of the specified type.",
            ),
        ),
        "тогда" | "then" => (
            ("Если Условие Тогда", "Отделяет условие от тела ветви."),
            (
                "If Condition Then",
                "Separates the condition from the branch body.",
            ),
        ),
        "каждого" | "each" | "из" | "in" => (
            (
                "Для Каждого Элемент Из Коллекция Цикл",
                "Перебирает элементы коллекции.",
            ),
            (
                "For Each Item In Collection Do",
                "Iterates over the items of a collection.",
            ),
        ),
        "по" | "to" => (
            (
                "Для Счётчик = Начало По Конец Цикл",
                "Задаёт включительную верхнюю границу счётчика.",
            ),
            (
                "For Counter = Start To End Do",
                "Specifies the inclusive upper bound of the counter.",
            ),
        ),
        "цикл" | "do" => (
            (
                "Для … Цикл\nПока … Цикл",
                "Отделяет заголовок цикла от его тела.",
            ),
            (
                "For … Do\nWhile … Do",
                "Separates the loop header from its body.",
            ),
        ),
        "экспорт" | "export" => (
            (
                "Процедура Имя() Экспорт\nФункция Имя() Экспорт",
                "Делает объявление доступным извне модуля.",
            ),
            (
                "Procedure Name() Export\nFunction Name() Export",
                "Makes the declaration accessible outside the module.",
            ),
        ),
        "перейти" | "goto" => (
            (
                "Перейти ~Метка",
                "Передаёт управление оператору с указанной меткой.",
            ),
            (
                "Goto ~Label",
                "Transfers control to the statement at the specified label.",
            ),
        ),
        "выполнить" | "execute" => (
            (
                "Выполнить СтрокаКода",
                "Выполняет переданную строку как код встроенного языка.",
            ),
            (
                "Execute CodeString",
                "Runs the specified string as script code.",
            ),
        ),
        "добавитьобработчик" | "addhandler" => (
            (
                "ДобавитьОбработчик Событие, Обработчик",
                "Подключает обработчик события.",
            ),
            ("AddHandler Event, Handler", "Attaches an event handler."),
        ),
        "удалитьобработчик" | "removehandler" => (
            (
                "УдалитьОбработчик Событие, Обработчик",
                "Отключает обработчик события.",
            ),
            ("RemoveHandler Event, Handler", "Detaches an event handler."),
        ),
        "асинх" | "async" => (
            (
                "Асинх Процедура Имя()\nАсинх Функция Имя()",
                "Объявляет асинхронный метод.",
            ),
            (
                "Async Procedure Name()\nAsync Function Name()",
                "Declares an asynchronous method.",
            ),
        ),
        "ждать" | "await" => (
            (
                "Ждать Обещание",
                "Приостанавливает асинхронный метод до завершения обещания.",
            ),
            (
                "Await Promise",
                "Suspends the asynchronous method until the promise settles.",
            ),
        ),
        "и" | "and" => (
            ("Левое И Правое", "Даёт истину, если оба операнда истинны."),
            ("Left And Right", "Returns true if both operands are true."),
        ),
        "или" | "or" => (
            (
                "Левое Или Правое",
                "Даёт истину, если хотя бы один операнд истинен.",
            ),
            (
                "Left Or Right",
                "Returns true if at least one operand is true.",
            ),
        ),
        "не" | "not" => (
            ("Не Выражение", "Инвертирует логическое значение."),
            ("Not Expression", "Negates a Boolean value."),
        ),
        "истина" | "true" => (
            ("Истина", "Логическое значение истины."),
            ("True", "The Boolean value true."),
        ),
        "ложь" | "false" => (
            ("Ложь", "Логическое значение лжи."),
            ("False", "The Boolean value false."),
        ),
        "неопределено" | "undefined" => (
            (
                "Неопределено",
                "Значение, обозначающее отсутствие определённого значения.",
            ),
            (
                "Undefined",
                "A value that indicates the absence of a defined value.",
            ),
        ),
        "null" => (
            (
                "NULL",
                "Значение, обозначающее отсутствие данных, например в результате запроса.",
            ),
            (
                "NULL",
                "A value that indicates missing data, for example in a query result.",
            ),
        ),
        _ => return None,
    };
    Some(match language {
        Some(ScriptVariant::English) => en,
        Some(ScriptVariant::Russian) => ru,
        _ if spelling.is_ascii() => en,
        _ => ru,
    })
}
