&AtClient
Procedure Start()
    Callback = New NotifyDescription("Finish", Notifications);
    Callback = New NotifyDescription("Step", ThisObject);
EndProcedure

&AtClient
Procedure Step(Parameters = Undefined) Export
EndProcedure

&AtClient
Procedure StartCallback()
    Callback = New CallbackDescription("StepCallback", ThisObject);
EndProcedure

&AtClient
Procedure StepCallback(Parameters = Undefined) Export
EndProcedure
