# Fish completions for whts
complete -c whts -s m -l model -r -d 'Модель agy' -a 'gemini-helium-low gemini-4-hydrogen-low gemini-4-carbon-low'
complete -c whts -s p -l plain -d 'Простой вывод без рамки и цветов'
complete -c whts -l color -d 'Принудительно включить цветное оформление'
complete -c whts -l cold -d 'Разовый запуск без фонового демона'
complete -c whts -l stop -d 'Остановить фоновый демон'
complete -c whts -l status -d 'Статус фонового демона'
complete -c whts -s v -l verbose -d 'Показать собранный снимок и время'
complete -c whts -s h -l help -d 'Справка'
