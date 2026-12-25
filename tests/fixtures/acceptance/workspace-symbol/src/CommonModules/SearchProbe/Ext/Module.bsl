Procedure AcceptanceExistingSymbol1306() Export
EndProcedure

Procedure TargetMethod() Export
EndProcedure

Procedure Direct() Export
    TargetMethod();
EndProcedure

Procedure Mentions() Export
    MissingMethod();
    Name = "MissingMethod";
EndProcedure
