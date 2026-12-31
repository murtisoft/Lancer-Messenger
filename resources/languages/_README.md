# Translating Lancer

1. Open any free LLM chat (Claude, ChatGPT, Grok, etc.) and upload `en.po`.
2. Ask, for example:
   > Translate this file to German. It's important that you preserve the text formatting. Only fill in `msgstr`, never change `msgid`, keep placeholders such as `{}` and `{0}`, and give me the complete file to download.
3. Save the result as `<code>.po` (for example `de.po`), using a code from the list below, in UTF-8.
4. Open `resources/_scripts/check-translation.html` in a browser and choose `en.po` and your file. Fix what it reports, then check again.
5. Read through the translation and fix mistakes. The checker cannot judge wording.
6. Test it: create a `languages` folder next to the Lancer program, put your file in it, restart Lancer and pick the language in the settings.

**Word order:** if your language needs the `{}` values the other way round, number them in `msgstr`: `{0}` is the first `{}` in the English text, `{1}` the second. Never change `msgid`.

LLMs sometimes cut long files short. The checker lists what is missing, so ask for those entries.

## Updating an old translation

1. Open `resources/_scripts/check-translation.html` and choose the new `en.po` and the old translation.
2. Press **Download updated file**. Your translations are kept, removed text is dropped and new text is added empty. Simple syntax mistakes listed as fixed are corrected in this file. The button is hidden while the file has broken lines, so fix those first.
3. Ask an LLM to fill in only the empty `msgstr` entries and return the complete file, or fill them in yourself.
4. Check it again and test it as above.

## Language codes

| Code | Language | Code | Language |
|---|---|---|---|
| `ar` | Arabic | `ja` | Japanese |
| `az` | Azerbaijani | `ko` | Korean |
| `bg` | Bulgarian | `lt` | Lithuanian |
| `bn` | Bengali | `lv` | Latvian |
| `ca` | Catalan | `ms` | Malay |
| `cs` | Czech | `nb` | Norwegian |
| `da` | Danish | `nl` | Dutch |
| `de` | German | `pl` | Polish |
| `el` | Greek | `pt` | Portuguese |
| `en` | English | `pt-BR` | Portuguese (Brazil) |
| `es` | Spanish | `ro` | Romanian |
| `et` | Estonian | `ru` | Russian |
| `fa` | Persian | `sk` | Slovak |
| `fi` | Finnish | `sl` | Slovenian |
| `fr` | French | `sr` | Serbian |
| `he` | Hebrew | `sv` | Swedish |
| `hi` | Hindi | `th` | Thai |
| `hr` | Croatian | `tr` | Turkish |
| `hu` | Hungarian | `uk` | Ukrainian |
| `id` | Indonesian | `vi` | Vietnamese |
| `it` | Italian | `zh-CN` | Chinese (Simplified) |
| | | `zh-TW` | Chinese (Traditional) |
