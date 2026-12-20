# Fish completions for whatsit
complete -c whatsit -s m -l model -r -d 'Модель agy' -a 'gemini-helium-low gemini-4-hydrogen-low gemini-4-carbon-low'
complete -c whatsit -l cold -d 'Разовый запуск без фонового демона'
complete -c whatsit -l stop -d 'Остановить фоновый демон'
complete -c whatsit -l status -d 'Статус фонового демона'
complete -c whatsit -s v -l verbose -d 'Показать снимок и время ответа'
complete -c whatsit -s h -l help -d 'Справка'
