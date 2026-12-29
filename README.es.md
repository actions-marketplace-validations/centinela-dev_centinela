<p align="center"><img src="./assets/logo.png" alt="Búho de Centinela" width="128" height="128"></p>

# Centinela

**Idioma:** Español · [English](./README.md)

Centinela le da una primera revisión amable a cada pull request e issue de un colaborador externo, para que llegue al mantenedor lista para revisar.
Publica un solo comentario en el idioma del autor (inglés o español), lo mantiene actualizado, etiqueta la contribución y define un estado del commit que puede bloquear el merge.
Un mantenedor revisa igualmente cada contribución.

## Por qué Centinela

- **Traiga su propia clave (BYOK):** Centinela no cobra por asiento. Los chequeos determinísticos cuestan $0 y las revisiones opcionales con IA se facturan directamente a su proveedor de modelos configurado según el consumo de tokens, con topes opcionales en USD.
- **Cero custodia de su código, cero checkout:** los diffs privados viajan directo desde su runner de GitHub a su proveedor de modelos sin pasar por un SaaS intermediario, y el código contribuido nunca se descarga ni se ejecuta.
- **Señal sin ruido:** los chequeos determinísticos filtran falta de contexto, riesgos en workflows y dependencias antes de gastar un solo token; una pasada crítica descarta falsos positivos antes de publicar y los hilos de sugerencias se cierran solos al subir el arreglo, mientras que los hallazgos para un mantenedor quedan abiertos hasta que este los confirme.

## Qué revisa

| Área         | Pull request                                                                                                             |
| ------------ | ------------------------------------------------------------------------------------------------------------------------ |
| Descripción  | Título Conventional Commit y las secciones de su plantilla de pull request                                               |
| Evidencia    | Capturas para cambios de interfaz, pasos de reproducción para correcciones, pruebas para código nuevo                    |
| Tamaño       | Líneas cambiadas sin lockfiles ni archivos generados; a las pull requests grandes se les pide dividir                    |
| Idioma       | Errores de escritura en las líneas agregadas; opcionalmente el registro del español y la paridad de claves de traducción |
| Seguridad    | Workflows, lockfiles, licencias, scripts de instalación, binarios, Unicode oculto, secretos, bloques codificados         |
| Identidad    | Commits con la identidad de un mantenedor sin firma verificada                                                           |
| Dependencias | Dependencias npm nuevas, su licencia y hace cuánto se publicó la versión                                                 |

Los reportes de error necesitan pasos para reproducirlo, comportamiento esperado y actual, la versión y el sistema operativo.
Los reportes que parecen una vulnerabilidad se dirigen a su política de seguridad.

Los resultados se agrupan en tres: **para avanzar** (el autor lo corrige), **requiere revisión de un mantenedor** y **sugerencias**, que nunca bloquean.
El estado falla mientras alguno de los dos primeros grupos tenga puntos. La etiqueta `triage: approved` los acepta para el contenido actual: sigue valiendo en un commit nuevo con el mismo árbol (un squash o un mensaje reescrito) mientras la revisión no encuentre nada nuevo, y cualquier otro push necesita una aprobación nueva.

En una revisión posterior, los puntos que no estaban antes se marcan como **nuevo**, y el comentario indica cuántos de la revisión anterior quedaron resueltos.
Quien contribuye por primera vez recibe una bienvenida con el enlace a su guía de contribución: `CONTRIBUTING.md`, `.github/CONTRIBUTING.md` o `docs/CONTRIBUTING.md`, o la ruta en `links.contributing`.

## Comandos y seguimiento

El autor o un mantenedor pueden comentar en una pull request o un issue:

- `/centinela recheck` ejecuta los chequeos de nuevo, por ejemplo cuando una dependencia ya tiene la antigüedad mínima o cambió la plantilla.
- `/centinela review` pide una revisión agéntica profunda con IA (solo mantenedores; agregue `--full` para omitir el delta incremental o `--again` para repetir en el mismo commit).
- `/centinela pause` detiene las revisiones automáticas en una pull request, y `/centinela resume` las reanuda y la vuelve a revisar (solo mantenedores).
- `/centinela resolve` resuelve los hilos de Centinela desactualizados o atendidos; `--all` resuelve todos los abiertos (solo mantenedores).
- `/centinela triage` ejecuta triage con IA sobre el issue: duplicados, ya resuelto en `main` y guía de contribución (solo mantenedores).
- `/centinela learn` cosecha revisiones recientes y regresiones post-merge (reverts y hotfixes) para proponer reglas aprendidas, `rules.astGrep` y `ai.pathInstructions` (solo mantenedores).
- `/centinela help` muestra los comandos.

Responder a un hilo de Centinela o mencionar `@centinela` contesta dudas con base en las reglas del proyecto y registra descartes para el autoaprendizaje. Centinela reacciona con 👀 al empezar y con 👍 al terminar.

## Revisión con IA, Triage de Issues y Autoaprendizaje

- **Revisión agéntica incremental en dos niveles (`ai.autoReview: "tiered"`):** corre una revisión rápida automática en pull requests externas listas y escala a revisión agéntica profunda con herramientas de solo lectura vía API de GitHub (`search_code`, `read_file`, `list_dir`, `list_open_prs`) + pasada verificadora liviana por hunks en PRs grandes, rutas críticas o bajo demanda. En pushes posteriores solo revisa archivos cuyo blob SHA cambió (inmune a `git merge main` y rebases), con topes por PR (`ai.maxAutoReviewsPerHour`, `ai.maxAutoReviewsPerPr`), límites opcionales en USD (`ai.maxCostUsdPerReview` como umbral que baja de `deep` a `fast` y luego omite la exploración, nunca corte duro: compara el peor caso, con hasta 64k tokens de salida en `deep` y 16k en `fast`, o en OpenAI 25k en ambos con GPT-5.6 y posteriores en su propia API y 16k en ambos en los demás casos, así que un tope menor que ese costo de salida siempre degrada; `ai.maxCostUsdPerMonth` sobre el costo registrado de las revisiones de PR en GitHub Actions, que también pausa las automáticas si no puede leer el historial o si un modelo configurado, o usado en el mes, no tiene precio en la lista, y excluye `verifyOpenThreads`, triage de issues, conversaciones, CLI local `--ai`, pequeñas carreras concurrentes y las revisiones que fallan o que un push o edición nueva cancela antes de terminar, que el proveedor puede cobrar igual; `/centinela review` sigue disponible; y `ai.showCost`; los costos se estiman con la tabla de precios de `src/lib/providers.mjs`, así que los topes son tan precisos como esos precios, y el umbral por revisión no se aplica a un modelo que no esté en ella) y soporte BYOK cero-SDK para Anthropic, OpenAI/OpenRouter, Gemini y GitHub Models.
- **Higiene de PR:** detecta conflictos de merge, ramas atrasadas, colisiones de migraciones SQL secuenciales, commits solapados entre PRs abiertas y fallos de CI, alternando entre `status: waiting-on-author` y `status: ready-for-maintainer`.
- **Gestión inteligente de Issues (`issues.aiTriage: true`):** distingue reportes técnicos con `archivo:línea` sin bloquearlos con formularios de usuario final, aplica etiquetas automáticas, detecta duplicados o bugs ya resueltos en `main` y redacta una guía breve cuando alguien ofrece abrir una PR.
- **Autoaprendizaje multiproyecto en 3 capas (`learnings`):** fusiona reglas globales compartidas (`<shared>/learnings/global.json`), reglas del stack activo (`<shared>/learnings/stacks/<stack>.json`) y reglas locales (`.github/centinela/learnings.json`). Cosecha comentarios de revisión, reacciones y regresiones post-merge recientes (PRs de revert y hotfix mediante `learnings.harvestRegressions` y `learnings.regressionLookbackDays`), clasifica cada hallazgo (`global`, `stack` o `repo`) con aislamiento de privacidad (`shareScope: "public-only"`), retira reglas ruidosas y propone reglas `rules.astGrep`, `ai.pathInstructions` y promociones a `rules.custom` sujetas a revisión de un mantenedor.
- **Flota multiproyecto y ejecución opt-in:** use el workflow reusable ([reusable-centinela.yml](./.github/workflows/reusable-centinela.yml)), herencia con `"extends"`, `npm run init -- --maintainer <login> --shared <owner>/centinela-memory@main --write`, la plantilla aislada de Nivel 2 ([examples/centinela-execute.yml](./examples/centinela-execute.yml)) y `npm run eval` para medir precisión y recall.

Un mantenedor aplica la etiqueta `centinela: ai-review` a una pull request, o comenta `/centinela review`, para que Claude haga una revisión profunda: primero congelamientos, fugas de memoria y rendimiento; después errores y casos borde, seguridad, parches que esconden un problema, desvíos de sus reglas escritas, pruebas que faltan o no prueban nada, y duplicación. Lee el diff, la versión completa de los archivos modificados, los archivos sin cambios que estos importan (imports relativos y `@/`) y las reglas del proyecto. Los hallazgos que caen en una línea modificada se publican como comentarios sobre esa línea (con el `ai.profile: "chill"` por defecto, solo los que conviene que vea un mantenedor; las sugerencias quedan plegadas en el resumen), en una revisión que solo comenta y nunca pide cambios, con una sugerencia que se aplica con un clic cuando el arreglo es una edición pequeña de esas líneas; el resto, con un resumen, va en un comentario aparte en el idioma del autor. Cuando la pull request cierra un issue del mismo repositorio (`Closes #123`), ese comentario también indica si cada issue enlazado está cumplido, parcial o pendiente. Centinela quita la etiqueta al terminar, así que volver a aplicarla después de un commit nuevo pide otra revisión; con el comentario, `--again` revisa el mismo commit otra vez.

- Solo los mantenedores pueden pedirla y corre una vez por commit, así que el gasto queda en sus manos.
- El diff y la descripción se pasan como datos no confiables, el modelo no tiene herramientas y sus hallazgos nunca cambian el estado de Centinela.
- Lee los archivos de `ai.rules` (`AGENTS.md` y `CLAUDE.md` por defecto) de la rama base como reglas del proyecto.
- Los archivos completos se agregan hasta `ai.maxFileTokens` (60.000 por defecto); un diff por encima de `ai.maxInputTokens` (180.000) no se envía. Revisar una pull request mediana cuesta algunos centavos de dólar.
- Una revisión posterior nunca repite un comentario en línea que ya publicó.

Soporta tanto llaves BYOK sin SDK (`anthropic-api-key`, `gemini-api-key`, `openai-api-key` + `openai-base-url` opcional, o `github-models-token` con `models: read`) como [federación de identidad](https://platform.claude.com/docs/en/manage-claude/wif-providers/github-actions) sin guardar ninguna API key; la configuración está en el [README en inglés](./README.md#ai-review-smart-issue-triage-and-self-learning).

La regla de federación es lo que protege su cuenta: los cuatro IDs no son secretos y aparecen en logs públicos, y cualquier workflow que pueda pedir un token de identidad puede intentar usarlos. No basta con exigir el repositorio, la rama y el evento, porque otro workflow del mismo repositorio también cumple. Dé a la regla el scope `workspace:inference` y una condición que nombre el archivo del workflow:

```text
claims.event_name in ["pull_request_target", "issue_comment", "issues", "pull_request_review_comment", "workflow_dispatch", "schedule"]
  && claims.workflow_ref == "<owner>/<repo>/.github/workflows/centinela.yml@refs/heads/main"
```

Incluya solo los eventos que use su workflow. Si también usa la plantilla de Nivel 2, acepte además `centinela-execute.yml`. Si cambia el nombre del archivo o de la rama principal, Claude responde 401 hasta que actualice la regla.

Una vez al día también da una primera revisión a las contribuciones abiertas que nunca vio, como las abiertas antes de instalar Centinela, hasta diez por ejecución. Revisa lo que espera al autor (`status: waiting-on-author` o `needs-info`). Tras `lifecycle.remindAfterDays` sin actividad del autor (14 por defecto) publica un único recordatorio en su idioma. El cierre está apagado por defecto; con `lifecycle.closeAfterDays` cierra la contribución esos días después del recordatorio, con un mensaje que invita a retomarla. Nunca toca contribuciones aprobadas, que esperan a un mantenedor, borradores ni las de mantenedores.

## Cómo se mantiene seguro

- Se ejecuta con `pull_request_target`, `issues`, `issue_comment` y un `schedule` diario, y nunca descarga ni ejecuta el código contribuido. Lee la pull request solo mediante la API de GitHub.
- Lee su configuración desde la rama base, así que una pull request no puede cambiar sus propias reglas.
- Si la API devuelve un diff incompleto, falla de forma segura y pide un mantenedor.
- Revisa de nuevo solo cuando cambia algo que lee: un commit nuevo, el título, la descripción, las etiquetas de activación o aprobación, o sus reglas.

## Instalación

Para agregar Centinela a otro repositorio en un solo paso con el CLI:

```bash
npx github:centinela-dev/centinela init --dir ../<repo> --mode all --provider anthropic --formality tu --write
npx github:centinela-dev/centinela check-config ../<repo>/.github/centinela.json
npx github:centinela-dev/centinela doctor --dir ../<repo>
npx github:centinela-dev/centinela review --staged --format prompt
```

También puede instalarlo globalmente (`npm i -g github:centinela-dev/centinela`) para ejecutar `centinela init`, `centinela doctor` y `centinela review` directamente.

Ejecute `centinela doctor` para diagnosticar versión de Node, configuración, credenciales BYOK locales, binarios `typos`/`ast-grep`, alineación del workflow y, en repositorios públicos, la [política de eventos](#repositorios-públicos-permitir-pull_request_target) (solo lectura con `gh`; `--offline` la omite). Ejecute `centinela review` localmente antes de abrir un PR (`--staged` lee solo el índice de git, `--base main` compara contra una rama, `--ai` activa revisión con IA BYOK y `--format prompt` genera un prompt estructurado para agentes como Claude Code, Cursor o Antigravity).

Use `--mode team` para repositorios privados o internos (genera un workflow más seguro con `pull_request`), `--mode external` para contribuciones externas o `--mode all` para ambos. Agregue `--schedule` si desea recordatorios diarios. Con `pull_request`, el workflow se lee de la rama de la pull request, así que `team` confía en que ningún autor del mismo repositorio lo edite.

O configúrelo manualmente:

1. Copie [examples/centinela.yml](./examples/centinela.yml) en `.github/workflows/centinela.yml` (o llame al workflow reusable [reusable-centinela.yml](./.github/workflows/reusable-centinela.yml)).
2. Agregue `.github/centinela.json` con lo propio de su proyecto. Todas las claves son opcionales; vea [Configuración](#configuración).
3. Opcional, para publicar con el nombre y el avatar de Centinela: instale la GitHub App de Centinela en el repositorio y guarde sus credenciales.

   ```bash
   gh variable set CENTINELA_APP_CLIENT_ID --body <client-id>
   gh secret set CENTINELA_APP_PRIVATE_KEY < centinela.private-key.pem
   ```

   Sin ellas publica como `github-actions`.

4. Después de la primera ejecución, marque el estado `centinela` como chequeo obligatorio en las reglas de la rama.

Con `mode: "external"` (por defecto), las contribuciones de mantenedores se omiten salvo que lleven la etiqueta `triage`. Use `"mode": "team"` o `"mode": "all"` para revisar automáticamente las PRs internas del equipo (con `pullRequest.relaxForTeam: true`, las faltas de plantilla o capturas bajan a sugerencia para miembros con permiso `write+`). Los borradores y los bots siempre se omiten.

### Repositorios públicos: permitir pull_request_target

GitHub bloquea `pull_request_target` en repositorios públicos salvo que una política de Actions lo permita. Una ejecución bloqueada termina en `startup_failure`, sin jobs ni logs, y no se puede volver a ejecutar, así que las pull requests no reciben revisión. Los repositorios privados no se ven afectados.

Permítalo solo para el workflow de Centinela en **Settings → Actions → Policies**, o ejecute esto con acceso de administrador al repositorio:

```bash
gh api -X POST repos/OWNER/REPO/actions/policies --input - <<'JSON'
{
  "name": "Allow Centinela events",
  "enforcement": "active",
  "conditions": { "workflow_path": { "include": [".github/workflows/centinela.yml"], "exclude": [] } },
  "rules": [{ "type": "restrict_action_events", "parameters": { "allowed_events": [
    "pull_request_target", "issues", "issue_comment", "pull_request_review_comment",
    "pull_request_review", "schedule", "workflow_dispatch"
  ] } }]
}
JSON
```

La política es una lista de permitidos para ese archivo: debe incluir todos los eventos que usa el workflow, o esas ejecuciones también se bloquean. Las organizaciones también pueden tener sus propias políticas. `centinela doctor` revisa las políticas del repositorio (no las de la organización) y las últimas ejecuciones. Después de una ejecución bloqueada, edite la descripción de la pull request para iniciar una nueva.

## Configuración

`.github/centinela.json` se combina sobre [src/defaults.json](./src/defaults.json) y ofrece autocompletado con `"$schema": "https://raw.githubusercontent.com/centinela-dev/centinela/v1/schema/centinela.schema.json"`: los objetos se combinan clave por clave y las listas reemplazan la lista por defecto.
La excepción es `paths.sensitive`, que siempre conserva la base incluida (workflows, lockfiles, `CODEOWNERS`, licencias, política de seguridad, `.npmrc`).
También soporta `ai.pathInstructions` (instrucciones por glob), `ai.profile` (`chill` colapsa sugerencias menores y `assertive` comenta todo en línea), `ai.agentPrompt` (prompt estructurado para agentes en `mode: "team"`), `pullRequest.walkthrough` (recorrido colapsable por capas con esfuerzo `1–5` y diagrama Mermaid validado), verificación de issues enlazados (`Closes #123` del mismo repositorio), comandos `/centinela pause|resume|resolve`, aprendizaje desde regresiones post-merge (`learnings.harvestRegressions` y `learnings.regressionLookbackDays`), reglas estructurales `rules.astGrep` (active `ast-grep: 'true'` en el workflow para instalar `ast-grep` verificado con SHA256; marcan para un mantenedor los archivos que `ast-grep` no pudo revisar) y `language.output` / `language.formality` (`usted` o `tu`) / `language.reviewLanguage`.
La tabla completa de claves está en el [README en inglés](./README.md#configuration).

Las secciones obligatorias salen de su plantilla de pull request: una sección con un comentario que guía al autor es obligatoria, y las listas de verificación o secciones como Screenshots o Notes son opcionales. Se aceptan sinónimos (Verification o Checks llenan Testing) y títulos en español.

Centinela detecta el stack desde la rama base (Electron, React, servidor Node, Swift, Rust), activa las reglas de cada paquete y lo nombra en el pie del comentario. Además revisa siempre los workflows y las actions (`action.yml`) modificados.
Con `rules.custom` puede convertir las reglas de su `AGENTS.md` en chequeos; vea [Stack packs](./README.md#stack-packs) y [Project rules](./README.md#project-rules).

## Probar un cambio

Ejecútelo contra una pull request real sin publicar nada:

```bash
GITHUB_REPOSITORY=owner/repo GH_TOKEN=$(gh auth token) \
  node src/centinela.mjs --dry-run --force --pr 123 --config ruta/a/centinela.json
```

`npm test` ejecuta las pruebas. Agregue `--review` para ver el tamaño del prompt de la revisión con IA; con `--dry-run` no llama a nada.
Centinela usa módulos nativos de Node.js y el SDK oficial de Claude, que solo se instala cuando la revisión con IA está configurada.

## Eventos de ejecución

Defina el input `run-events-file` (o `CENTINELA_RUN_EVENTS_FILE`) con una ruta y Centinela agrega una línea JSON cada vez que una ejecución publica un resultado: los chequeos determinísticos, la revisión con IA o el triage de issues con IA.
Un triage de issues con IA cuya llamada al modelo falla no publica nada, pero igual reporta su resultado y su costo.
Un issue que pasa los chequeos también se reporta, aunque Centinela no deje un comentario en él; la revisión diaria de pendientes omite esos casos.
Las ejecuciones en seco y las contribuciones omitidas no reportan nada.

```yaml
- uses: centinela-dev/centinela@v2
  with:
    run-events-file: ${{ runner.temp }}/centinela-events.jsonl
```

Con el workflow reusable, pase una ruta relativa al workspace; el archivo se sube como el artefacto `centinela-run-events`.

```yaml
jobs:
  centinela:
    uses: centinela-dev/centinela/.github/workflows/reusable-centinela.yml@v1
    with:
      run-events-file: centinela-events.jsonl
    secrets:
      CENTINELA_APP_PRIVATE_KEY: ${{ secrets.CENTINELA_APP_PRIVATE_KEY }}
      ANTHROPIC_API_KEY: ${{ secrets.ANTHROPIC_API_KEY }}
```

Pase solo los secretos que use: `CENTINELA_APP_PRIVATE_KEY`, `ANTHROPIC_API_KEY`, `OPENAI_API_KEY` o `GEMINI_API_KEY`. Evite `secrets: inherit`, pensado para entregar todos los secretos del repositorio.

Cada línea sigue [`schema/run-event.schema.json`](./schema/run-event.schema.json): números de repositorio y de pull request, resultado, conteos por grupo, ids de reglas, una huella acotada al repositorio por hallazgo, las etiquetas que Centinela aplicó, versión del motor, si la configuración salió de la rama principal, tokens y costo estimado.
Nunca incluye código, texto de comentarios, rutas de archivos ni logins, así que puede subir el archivo como artefacto o alimentar un tablero sin exponer la contribución.
Defina el input `cloud-url` (el workflow reusable también lo recibe en `with:`), o la variable de repositorio u organización `CENTINELA_CLOUD_URL` que leen [examples/centinela.yml](./examples/centinela.yml), el workflow reusable y un workflow de `centinela init`, para enviar los mismos eventos a un servidor de Centinela Cloud.
Si el servidor no responde o no está disponible, Centinela lo intenta hasta tres veces antes de registrar el fallo.
El job se autentica con su propia identidad de GitHub Actions, así que necesita `id-token: write` y ningún secreto adicional; la audiencia del token es el origen de la URL; está apagado mientras no lo defina. Ese token también nombra el repositorio, la rama y el actor, así que el servidor los ve aunque el evento no los incluya.
Desde código, pase `onRunComplete(event)` a `triagePullRequest`, `triageIssue` o `runAiReview`; un reporter que lanza un error se registra y nunca hace fallar la revisión.

## Versiones

Fije `centinela-dev/centinela@v2` para la última versión compatible, o un SHA completo para revisar usted mismo cada actualización.
Una regla o un mensaje nuevo cambia la versión de las reglas, así que cada contribución abierta se revisa una vez más después de actualizar.

## Licencia

[Apache-2.0](./LICENSE)
