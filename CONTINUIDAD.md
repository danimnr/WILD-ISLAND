# Continuidad de Wild Island

## Objetivo acordado
Aplicación personal para Windows 11 inspirada visualmente en la island de Bloom (https://github.com/little-systems/bloom). Implementación propia; no se ha auditado Bloom ni se atribuye inseguridad a su repositorio.

## Decisiones del usuario
- Solo island. No sustituir, ocultar ni modificar la barra de tareas.
- Estética lo más cercana posible a Bloom: cápsula negra en borde superior, esquinas redondeadas, expansiones suaves.
- Estética y bajo consumo tienen igual prioridad.
- Primera entrega: música real y estado del equipo (hora, fecha, batería cuando exista).
- Visible en compacto; expandir al pasar el ratón.
- Solo monitor principal. Varios monitores fuera del alcance actual.
- Documentar el trabajo en Markdown para que otra IA pueda continuar.
- Corrección solicitada tras probar la primera entrega: negro puro (no gris), tamaño compacto ajustable con preferencia más ancho y bajo, y despliegue/plegado sin pops ni cortes.

## Arquitectura elegida
Tauri 2 con Rust para integración Windows y TypeScript/CSS sin framework para interfaz. No React, Electron, servicios externos, administrador, inicio automático ni captura de audio. WebView2 ya está instalado.

La música usa GlobalSystemMediaTransportControlsSessionManager de Windows, con notificaciones de cambios. Las aplicaciones deben publicar su sesión multimedia; no se inventan datos si no hay sesión. Estado de batería mediante GetSystemPowerStatus. La hora se actualiza al cambiar el minuto. No habrá visualizador de frecuencias falso.

## Contrato de integración
- `get_snapshot`: `{ media: null | { title, artist, album, artwork, playing, can_play_pause, can_previous, can_next }, battery: null | { percent, charging } }`.
- Evento `snapshot`: mismo objeto.
- `media_action({ action })`: `toggle`, `previous` o `next`.
- `set_surface_mode({ mode: 'compact' | 'transition' | 'expanded' }) -> boolean`: región nativa sin redimensionar el canvas; devuelve falso si pantalla completa rechaza una región no compacta.
- `get_appearance() -> { width, height }` y `set_appearance({ appearance: { width, height } })`: dimensiones compactas persistentes en `app_config_dir/appearance.json`; ancho 280–560, alto 32–64, predeterminado 380×42.
- `quit`: salir.
- `get_backend_error` y evento `backend-error`: informar fallos nativos en español.
- Ventana transparente sin marco, siempre encima, sin entrada en barra de tareas. Canvas lógico estable de 600×260; superficie compacta personalizable y expandida 420×230. La región Win32 limita dibujo/interacción al área necesaria, incluida sombra.
- Ocultar durante pantalla completa real; no confundir con ventanas maximizadas ni escritorio.

## Distribución de archivos
- `src/`, `index.html`, `package.json`, configuración TypeScript/Vite: interfaz.
- `src-tauri/`: integración nativa, configuración y permisos Tauri.
- `iniciar.cmd`: lanza release; si falta el ejecutable, instala dependencias con `npm ci` cuando sea necesario y compila.
- `.gitignore`: excluye dependencias y compilaciones.

## Entorno comprobado
Node 24.22.1, npm 11.19.1, cargo 1.98.1, rustc 1.98.1, destino x86_64-pc-windows-msvc, Visual Studio 18 Community con herramientas C++, WebView2 instalado. No hay SDK dotnet en PATH.

## Estado actual
Vista inicial actual: compacto solo hora; hover abre reloj/fecha/batería sin reproductor. Se mantienen negro puro, animación reversible, canvas estable y ajustes de tamaño. Marco Win32 retirado y repintado no cliente desactivado sin perder activación/foco. Compilado y probado con clics de sistema y capturas reales; aplicación abierta sin depuración. Tamaño del usuario conservado (280×32 observado), Restablecer vuelve a 380×42.

## Límites de la verificación
- La batería física y Spotify no se probaron por separado. La prueba multimedia utilizó un reproductor local propio en Chromium, sin servicios externos.
- El escalado observado fue 100 %. No se probaron otros DPI, cambios de monitor principal, suspensión/reanudación ni sesiones largas.
- Pantalla completa comprobada con ventana nativa de prueba, no con juegos exclusivos.
- No hay garantía de impacto nulo: la muestra de CPU es breve y la memoria de WebView2 es significativa.

Para inspección durante las pruebas se puede arrancar únicamente el proceso de prueba con `WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS=--remote-debugging-port=9223` y conectar CDP. No habilitar depuración remota en la configuración distribuida.

## Registro de trabajo
- Interfaz implementada en `src/main.ts` y `src/style.css`, con SVG propios y tipografía local. Hover y teclado, controles según capacidades, estados vacíos, errores visibles y respeto a movimiento reducido.
- Dependencias instaladas con `npm.cmd install`; generado `package-lock.json`. npm advirtió sobre el script postinstall de esbuild no incluido en allowScripts; la compilación posterior sí terminó correctamente.
- `npm.cmd run build`: correcto (TypeScript y Vite). Salida observada: CSS 7,16 kB y JS 11,16 kB antes de gzip. Esto NO mide la memoria del proceso ni prueba la integración nativa.
- Backend implementado en `src-tauri/src/{main,media,desktop,state}.rs`. GSMTC funciona en un hilo MTA dedicado; suscripciones retiradas al cambiar sesión. Carátulas raster limitadas a 2 MiB. Batería cada 30 segundos y comprobación de pantalla completa cada 750 ms.
- Hay salida desde bandeja del sistema y menú de la island. Los errores de arranque usan un diálogo nativo y los errores de servicios se comunican a la interfaz.
- Primera compilación nativa detectó `focused` no válido en el esquema Tauri. Corregido a `focus: false` tras consultar el esquema instalado.
- Segunda compilación detectó que `windows 0.58` no implementa `Future` para operaciones WinRT. Corregidas las llamadas a `.get()` exclusivamente dentro del hilo MTA dedicado; el hilo UI no espera al proveedor. Eliminados los envoltorios async innecesarios de lectura y control. La espera de eventos/canal sigue usando notificaciones, sin sondeo musical.
- Compilación release correcta con `npm.cmd run tauri build -- --no-bundle`. Binario: `src-tauri/target/release/wild-island.exe`.
- Primera ejecución real: reloj, expansión y contracción nativa 300×68 ↔ 420×250 comprobados. Reproductor local de prueba publicando GSMTC: título, artista, carátula y capacidades recibidos; pausa/reanudación y siguiente/anterior operaron el reproductor real desde los botones de la island. Salida desde menú comprobada con código 0.
- Incidencia reproducida en ejecución: Windows sin sesión (y sin portada al iniciar un proveedor) devolvió interfaz nula como `Error(S_OK)` en `windows 0.58`, no solo `E_POINTER`. Ajustada la interpretación de retornos nulos en `GetCurrentSession` y `Thumbnail`. Tras recompilar y reiniciar: `media: null`, `battery: null`, `get_backend_error: null`, sin errores de consola. No se suprimen HRESULT fallidos.
- Inspección visual real del compacto y expandido realizada. Para automatización CDP, `page.evaluate` del navegador asistido puede usar un mundo aislado: para acceder a `window.__TAURI_INTERNALS__` se usó sesión CDP `Runtime.evaluate` en el contexto principal. Este detalle afecta a las herramientas de prueba, no a la aplicación.
- Creado `README.md` con uso, compilación, requisitos y límites. No hay instalador ni firma digital.
- Prueba nativa con ventana WinForms propia: PASS maximizada normal (island visible), PASS pantalla completa (oculta), PASS cierre de pantalla completa (restaurada). Comprobación mediante `IsWindowVisible`, no solo estado del DOM. El banco de prueba requirió vincular temporalmente la entrada de hilos para obtener primer plano; otros intentos se abortaron por restricciones de activación de Windows, sin atribuirlos a fallos de la aplicación.
- Medición inicial de 12,01 s con inspección CDP habilitada, sin reproducción y en compacto: 7 procesos incluyendo descendientes WebView2, CPU 0,005 % del equipo, 0,0156 s de CPU acumulada, working set sumado 391,2 MiB y memoria privada sumada 192,9 MiB. Es una muestra breve; el working set puede contar páginas compartidas varias veces.
- Repetida prueba multimedia sobre el binario corregido: controles pausa/reanudación y siguiente/anterior, título y portada; `get_backend_error` nulo. Al cerrar el reproductor: `media: null`, `battery: null`, error nulo. No se ha probado una batería física ni Spotify por separado.
- `iniciar.cmd` cambiado para abrir release directamente (compilar solo si falta el ejecutable), evitando mantener Vite y compiladores durante uso diario. Lanzador ejecutado correctamente.
- Medición final de release sin depuración, muestra de 12,02 s: 7 procesos propios y descendientes WebView2, 0,0781 s de CPU acumulada (0,027 % del equipo), working set sumado 353,5 MiB, memoria privada sumada 161 MiB. La CPU está normalizada por procesadores lógicos; no es el porcentaje de un solo núcleo. No interpretar working set sumado como RAM exclusiva. Se obtuvo el árbol con `Win32_Process.ParentProcessId` y se sumaron CPU/WorkingSet64/PrivateMemorySize64 de `Get-Process` al principio y al final.

## Continuar el proyecto
La memoria de WebView2 es el coste principal observado; no describir esta versión como de consumo despreciable. Antes de decidir optimizaciones, medir con reproducción real y durante sesiones largas. Cualquier cambio de arquitectura debe mantener la estética y la integración nativa que el usuario prioriza por igual. No añadir funciones, varios monitores o modificación del shell sin que el usuario lo solicite.

## Corrección visual implementada
- Fuente del color gris: `--surface: #08090b` e iluminación interna. Se sustituye por negro puro sin tinte en la superficie.
- Problema de geometría: la primera versión cambia HWND/WebView entre dos tamaños instantáneamente y anima CSS simultáneamente; el centro y el viewport saltan aunque CSS interpole el borde.
- Diseño elegido: canvas nativo fijo 600×260 lógicos. Región Win32 ajustada al compacto, transición (unión de ambos tamaños) o expandido, evitando bloquear las aplicaciones bajo la parte transparente en reposo. No enviar geometría a Windows en cada frame.
- Nuevo tamaño compacto predeterminado 380×42; rango de ancho 280–560 y alto 32–64, guardado en configuración local. Expandido conserva 420×230.
- La interfaz espera confirmación de región antes de animar, permite un repintado de WebView2 con dos requestAnimationFrame y recorta la región al terminar la transición CSS real. No hay temporizador fijo de cierre de 250 ms, bucle RAF permanente ni IPC por frame.
- Backend actualizado: `appearance.rs` valida/guarda configuración local mediante archivo temporal y reemplazo. Mutaciones de HWND y región serializadas en hilo de escritorio; comandos asíncronos esperan confirmación sin bloquear el hilo UI. Liberación de HRGN en fallo, transferencia de propiedad a Windows en éxito.

### Verificación de la corrección
- `npm.cmd run tauri build -- --no-bundle`: correcto, TypeScript/Vite y Rust release. `src-tauri/target/release/wild-island.exe` actualizado.
- Superficie calculada `rgb(0, 0, 0)` sin iluminación interna; inspección visual mediante WebView y captura real del escritorio, no solo vista previa web.
- Menú Tamaño de la isla probado con teclado: ancho máximo 560 y alto mínimo 32; luego guardado 420×36 y comprobada persistencia tras reiniciar. Controles de rango, lectura numérica y miniatura proporcional disponibles.
- Geometría Win32 observada: HWND 600×260 y posición constantes entre compacto/expandido. Regiones observadas 380×54, 420×250 y, tras personalizar/restaurar, 420×48. `WindowFromPoint`/`GetAncestor` confirmaron que los laterales y el fondo transparentes no capturan aplicaciones subyacentes.
- Muestreo RAF temporal: centros de superficie estables en x=300 y viewport siempre 600 durante apertura, cierre y reversión. Cierre inicial: 57 frames intermedios; apertura repetida: 59. Prueba de reversión registró compacto → desplegando → plegando → desplegando, sin reinicio de la geometría.
- Se observó una pausa de 91,8 ms durante la primera apertura antes de añadir la barrera de repintado. Con el ajuste, primera apertura de un proceso nuevo: 59 frames intermedios y máximo intervalo observado de 11,7 ms durante el movimiento. Muestra puntual en este equipo, no garantía de FPS en todo hardware o bajo carga.
- Movimiento reducido emulado en WebView2: compacto inmediato 420×36, cero animaciones activas; expansión también probada. Restaurada la preferencia normal al terminar.
- Pantalla completa nativa: PASS maximizado visible, PASS pantalla completa oculta, PASS restauración visible en compacto. Reversión rápida repetida después y cero animaciones activas al finalizar.
- Sin errores de consola observados. Servidor de depuración retirado; aplicación abierta desde `iniciar.cmd`. Script temporal de inspección retirado al finalizar.

### Nota de mantenimiento
`tsconfig.json` añade `ES2024.Promise` para tipar `Promise.withResolvers`, utilizado por la barrera finita de repintado. Requiere WebView2 actualizado. No volver a redimensionar HWND en hover ni restaurar temporizadores de cierre fijos: desincronizan región y animación, especialmente al invertirla.

## Artefactos al pulsar la cápsula
- El usuario aportó captura con rectángulos azul claro visibles por los laterales del compacto tras hacer clic. Se trata como evidencia; no se repite la versión anterior para confirmar el fallo.
- Los botones conservaban `appearance: auto` aunque tenían fondo transparente y borde cero. El tema nativo puede pintar estados de pulsación/foco fuera de la forma negra propia.
- Corrección en `src/style.css`: `appearance: none` y `-webkit-appearance: none` para botones. Se conservan estilos propios y `:focus-visible`; los sliders mantienen su apariencia nativa. No se cambia la geometría ni la animación.
- `npm.cmd run tauri build -- --no-bundle`: correcto. Aplicación real Windows: compacto mantenido en `:active` mediante ratón, `appearance: none`, fondo transparente y sin rectángulos azules en captura. Escape mantiene foco visible de teclado (contorno propio, no fondo nativo). Apertura por clic y menú Tamaño de la isla comprobados; todos los botones usan apariencia propia y los sliders conservan `auto`. Sin errores de consola.
- El tamaño guardado había cambiado a 280×32 desde la sesión anterior; no se sobrescribió. Un primer paso del banco de pruebas esperaba el antiguo alto 36 y expiró; se corrigió la comprobación para respetar la configuración real. Esto no fue un fallo de plegado.
- Versión corregida abierta desde `iniciar.cmd` después de cerrar la inspección CDP. Sin cambios en animación, geometría o configuración del usuario.

## Vista inicial centrada en el reloj
- Nuevo criterio del usuario: compacto solo con la hora; el hover no debe abrir música. Los botones de funciones, incluido música, se añadirán cuando se soliciten.
- `src/main.ts`: retirados iconos musicales, portada, textos/controles de reproducción y sus manejadores de la interfaz. Panel inicial neutro con reloj grande; fecha/batería y acceso a ajustes conservados. Ambos relojes comparten actualización alineada al minuto y etiqueta accesible sin música.
- `src/style.css`: eliminado estilo del reproductor y centrado el reloj compacto sin columnas laterales vacías. Animación y geometría nativa sin cambios.
- Integración GSMTC del backend deliberadamente conservada: esta petición cambia la presentación, no elimina el trabajo de integración para el futuro acceso a música. El frontend consume únicamente batería del snapshot y no renderiza ni controla sesiones.
- Bandeja: tooltip neutral «Wild Island». `README.md` actualizado. `npm.cmd run tauri build -- --no-bundle` correcto (TypeScript/Vite y Rust release).
- Smoke en aplicación Windows: compacto con un único elemento de hora y centro exacto; sin imágenes ni reproductor. Hover muestra reloj grande/fecha, ambos relojes coinciden. Ajustes abren y Volver recupera la vista neutra; tamaños guardados 280×32 intactos. Escape/plegado y salida probados. Capturas de compacto y expandido observadas; sin errores de consola.
- Inspección cerrada y versión final abierta desde `iniciar.cmd`, sin puerto de depuración.

## Rectángulos persistentes: marco Win32
- El usuario volvió a aportar captura: los rectángulos azules siguen apareciendo y también en expandido. La corrección CSS de botones no resolvió el problema nativo; las capturas internas de WebView no eran prueba suficiente.
- Inspección de estilos, sin repetir el fallo anterior: HWND `Style=0x14C80000`, `ExtendedStyle=0x00040118`. Conserva `WS_CAPTION` y `WS_EX_WINDOWEDGE` aunque `decorations=false`. `DWMWA_NCRENDERING_ENABLED=0`: desactivar DWM no basta, ya estaba desactivado.
- Evidencia en Tao 0.38, `window_state.rs::to_window_styles`: asigna WS_CAPTION y WS_EX_WINDOWEDGE a ventanas top-level independientemente de MARKER_DECORATIONS. Solo la geometría ajustada elimina esos bits. `WM_NCACTIVATE` termina en DefWindowProc.
- Corrección en `desktop.rs::place`: retirar WS_CAPTION/WS_THICKFRAME y WS_EX_WINDOWEDGE/WS_EX_CLIENTEDGE; aplicar SWP_FRAMECHANGED cuando cambien los estilos, antes de recortar/mostrar. Se conservan activación, foco de teclado, topmost y menú/Alt+F4. Sin bucle por frame ni cambios de CSS.
- Verificación realizada con clic real de sistema y captura del escritorio, no solo screenshots CDP; resultados completos al final de esta sección.
- Primera prueba nativa de esta corrección: estilos retirados (`0x14080000` / `0x00040018`), expandido limpio, pero captura real del compacto activo aún mostraba bloques. No se dio por solucionado.
- Añadido callback de subclasificación Win32 en el hilo UI durante `Desktop::new`: no pintar WM_NCPAINT (la ventana no tiene marco) y pasar WM_NCACTIVATE a la cadena de Tao con lParam=-1. Esto conserva su lógica de foco/activación pero impide a DefWindowProc pintar un título detrás del cliente transparente. Contrato documentado por Microsoft: https://learn.microsoft.com/en-us/windows/win32/winmsg/wm-ncactivate .
- El callback se retira en WM_NCDESTROY. Sin capturas globales, sin sondeo y sin asignaciones por mensaje. Se habilita Win32_UI_Shell para SetWindowSubclass/DefSubclassProc.
- Compilación final `npm.cmd run tauri build -- --no-bundle` correcta. Clics reales vía API de entrada de Windows activaron la island y abrieron el menú; GetForegroundWindow confirmó primer plano. Estilos sin título/borde antes y después (`0x14080000` / `0x00040018`).
- Inspeccionadas capturas reales de expandido/menú y compacto activo: sin bloques azules. Escape de sistema plegó correctamente y conservó contorno accesible. Además, tres ciclos directos WM_NCACTIVATE (inactivo/activo) y RedrawWindow con repintado de marco, en cada estado, sin artefactos en las capturas posteriores.
- Límite del banco de pruebas: la ventana WinForms auxiliar no consiguió primer plano, por lo que NO se declara verificado un cambio real de foco entre esas dos ventanas. Sí se comprobaron activación real de la island por clic, los mensajes nativos indicados y foco de teclado.
- Cierre limpio confirmado con proceso propio y handle conservado: ExitCode=0. Una comprobación previa con Get-Process no pudo leer correctamente el código; no atribuirlo a un crash. Callback retirado al destruir la ventana.
- Versión final abierta con `iniciar.cmd`. Script temporal de prueba retirado. No volver a cerrar este defecto basándose solo en imágenes de WebView: el pintado Win32 queda fuera de ellas.

## Repositorio GitHub
- Repositorio privado creado en la cuenta del usuario: https://github.com/danimnr/WILD-ISLAND .
- Historial local inicializado con rama `main`. Identidad Git tomada de la configuración existente del usuario.
- Se excluyen node_modules, dist, target, esquemas generados de Tauri, archivos .env y logs. Revisión previa de archivos publicables sin claves privadas ni tokens reconocibles.
- Código, lockfiles, icono propio, lanzador, README y este documento forman la entrega. Para publicar cambios posteriores: crear commit y ejecutar `git push origin main`; no incluir binarios generados ni credenciales.

## Estado v2: pestañas, ajustes y ocultación (diciembre 2026)
Petición del usuario: funcionalidades tipo NotchPixel (núcleo local + controles rápidos + capturas + selector de color), interfaz muy pulida, personalizable y fluida (entradas y salidas animadas en todo), arrastrar documentos a la isla, cogerlos y soltarlos en otro sitio, y opción para ocultar la isla hasta pasar el ratón por la zona. Quedan fuera por decisión del usuario: barra de tareas propia, Start, PC Deck, fondos animados, chat/stream, web drawer, clima/divisas/letras, archivos al móvil por QR.

### Estilo y movimiento
- Tipografías locales (sin red) de @fontsource-variable: Nunito (predeterminada, la usan FLIX/RAMPLIN), Inter y JetBrains Mono, más fuentes del sistema. Criterios tomados de C:/PROYECTOS/RAMPLIN/RAMPLIN_DESIGN.txt: sin pops, salidas reales, animaciones interrumpibles, nada de blur en contenido animado, movimiento reducido respetado.
- `src/motion.ts`: único sistema de animación (animateIn/animateOut, keyedList con FLIP, swapContent, glide interrumpible, ms() escalado por la velocidad del usuario). Todo contenido que aparece/desaparece debe pasar por él. `src/ui.css`: primitivas compartidas (.wi-btn, .wi-switch, .wi-range, .wi-tile…).

### Arquitectura
- Canvas nativo fijo 600×320; expandido 420×280 (región 300 con sombra). `SurfaceMode`: compact, transition, expanded, hidden (zona caliente de 3 px), strip (340×30).
- Frontend: `src/main.ts` (máquina de estados de la isla, región nativa, ocultación, tira), `src/shell/tabs.ts` (barra de pestañas con indicador deslizante, insignias, chips de estado), `src/shell/settings.ts` (Ajustes: Aspecto, Tamaño, Comportamiento, Funciones), `src/prefs.ts` + `prefs.rs` (preferencias de interfaz en prefs.json), `src/appearance.ts`.
- Cada función es un módulo: `src/tabs/<id>.ts|css` (contrato en `src/tabs/types.ts`, registro en `src/tabs/index.ts`) + `src-tauri/src/<id>.rs` (init y comandos registrados con los marcadores REGISTER-* de main.rs). `store.rs`: JSON atómico en el directorio de configuración.
- Persistencia nativa: appearance.json (ancho, alto, color, blur, fuente, auto_hide, fullscreen), prefs.json (acento, velocidad, retardos, hora, pestañas ocultas, últimas pestañas, opciones de módulos), más un JSON por módulo (clipboard, shelf, mic).

### Funciones
| Pestaña | Contenido | Notas |
|---|---|---|
| Inicio | reloj, fecha, batería | |
| Música | GSMTC: carátula, progreso con seek, play/prev/next | sin letras |
| Portapapeles | texto, enlaces, imágenes, archivos, fijar, buscar | escucha por AddClipboardFormatListener; respeta formatos de exclusión de gestores de contraseñas |
| Estantería | soltar archivos en la isla, arrastrarlos fuera (SHDoDragDrop), miniaturas | referencias, no copias, salvo ajuste |
| Recordatorios | recordatorios con repetición, aplazar, temporizador de enfoque | planificador sin sondeo; reanuda tras suspensión |
| Widgets | reloj, mundial, calendario, tareas, nota, cuenta atrás, batería, rendimiento, progreso, calculadora, cronómetro | solo dentro de la isla (no anclables al escritorio) |
| Controles | volumen, brillo (WMI/DDC), Wi-Fi, Bluetooth, modo de energía | sin Night light/Focus (no hay API pública) |
| Herramientas | captura, recorte (ms-screenclip), grabación (Game Bar, Win+Alt+R), selector de color | |
| Avisos | lista de notificaciones de Windows | solo mientras la pestaña está abierta |
| (oculto) Mic | Ctrl+Alt+M silencia todos los micrófonos; chips de silenciado y temporizador de llamada | |
| Tira | en pantalla completa (si se elige «Tira de estado»): CPU, RAM, GPU, red, hora | sin FPS (requiere ETW/inyección) |

### Ocultar hasta pasar el ratón
Ajustes > Comportamiento. La cápsula sube fuera de pantalla (región nativa = banda de 3 px, y el blur nativo se apaga mientras está oculta). Al entrar en la banda se revela y se despliega; al salir se pliega y, tras el retardo de ocultación, vuelve a esconderse. Verificado con ratón real: oculta → revela → oculta.

### Limitaciones y verificación
- Verificado en ejecución real: arranque, apariencia persistida, ocultación/revelado con ratón real, capturas de todas las pestañas, captura del portapapeles real, CPU en reposo 0,031 s/15 s (≈0,01 % del equipo), memoria de 7 procesos WebView2 ≈ 440 MiB (working set sumado) / 236 MiB privada, con CDP conectado. 60 pruebas Rust pasan.
- NO verificado con interacción real: soltar archivos sobre la isla y arrastrarlos fuera (el banco de pruebas no puede crear arrastres OLE visibles desde esta sesión), tira de pantalla completa con un juego, brillo WMI en portátil, Win+Alt+R, selector de color nativo, atajo Ctrl+Alt+M (en esta máquina está ocupado por otra aplicación y la isla lo avisa), blur con la nueva geometría de ocultación.
- Con la ocultación activa, soltar un archivo exige llevar el ratón al borde superior (banda de 3 px).
- Las notificaciones de Windows no emiten eventos para exe sin identidad de paquete (NotificationChanged falla con 0x80070490): por eso Avisos consulta cada 1–5 s solo con la pestaña abierta.
- El panel de Ajustes y las pestañas se animan con transform/opacity; la silueta de blur se actualiza mediante muestreo solo durante el movimiento.

## Desenfoque real corregido (6 de diciembre de 2026)
- El usuario informa de que el desenfoque no funciona. La implementación utilizaba `ACCENT_ENABLE_BLURBEHIND` (estado 3), retirado en Windows 11 22H2 y posteriores; un retorno BOOL correcto no probaba que Windows dibujase el efecto.
- Se probaron en la aplicación real las alternativas de Acrylic (estado 4) y `DWMWA_SYSTEMBACKDROP_TYPE`: podían dibujar un rectángulo de 600×320 fuera de la cápsula, aunque `GetWindowRgn` confirmase la región correcta. No se conservan esas alternativas.
- `src-tauri/src/blur.rs` utiliza ahora `CreateHostBackdropBrush` y `DWMWA_USE_HOSTBACKDROPBRUSH`, con un `DesktopWindowTarget` por debajo de WebView2. El recorte se aplica a los visuales de composición, no solo al HWND: cuerpo redondeado y hombros mediante doce franjas conservadoras reutilizadas por lado. Sin capturas del escritorio, servicios externos ni blur CSS simulado.
- El compositor y su DispatcherQueue se crean en el hilo UI; el hilo de escritorio inicializa WinRT MTA antes de actualizar sus objetos ágiles. Al ocultarse o desactivarse, se retira el árbol visual. La región de entrada Win32 se conserva y el HWND no cambia de tamaño.
- Corregido además el import de `MONITORINFOF_PRIMARY`: pertenece a `UI::WindowsAndMessaging`, no a `Graphics::Gdi`; el import existente impedía compilar el backend.
- Compilación completa `npm.cmd run tauri build -- --no-bundle` correcta. Persisten tres avisos de código de selección de monitores sin utilizar, ajenos al desenfoque.
- Verificación en release Windows con capturas reales del escritorio: patrón externo de rayas azules/blancas y después rojas/blancas; rayas nítidas fuera de la isla y desenfocadas dentro, con actualización del color del fondo real. Compacto, expandido, desactivación/reactivación desde Ajustes y ocultación completa sin rectángulo residual comprobados. `WindowFromPoint` confirma interacción dentro y paso al fondo fuera; HWND observado siempre 600×320.
- Reinicio con `blur: true` persistido: efecto visible y configuración 280×32, Inter y ocultación automática conservadas. Sin errores JavaScript observados; el backend conserva el aviso previo de Ctrl+Alt+M ocupado por otra aplicación, no un fallo del desenfoque.
- Inspección cerrada y release final abierta desde `iniciar.cmd`, sin depuración remota. Ventana auxiliar de contraste, scripts y capturas temporales retirados.
- Límites de esta comprobación: escala 100 %, transparencia de Windows activada. No se han probado otros DPI, RDP ni políticas de ahorro/transparencia desactivada. El material depende de las políticas de transparencia de Windows. Contrato oficial: https://learn.microsoft.com/en-us/windows/win32/api/dwmapi/ne-dwmapi-dwmwindowattribute y https://learn.microsoft.com/en-us/uwp/api/windows.ui.composition.compositor.createhostbackdropbrush .

## Icono de Estantería
- Sustituida la flecha de descarga por documentos sobre una balda en `src/tabs/shelf.ts`, conservando el estilo lineal del resto de pestañas. El mismo símbolo se reutiliza en la pestaña y el estado vacío. Inspección visual realizada en la interfaz web; sin cambios en el comportamiento de los archivos.

## Multimonitor y brillo por pantalla (6 de diciembre de 2026)
Diseño, contratos y reparto: [PLAN-MULTIMONITOR.md](PLAN-MULTIMONITOR.md). Estado: implementado, compilado y probado en este equipo; **sin commit ni push** de estos cambios.
- Una isla (ventana `island-<hash>-<n>`) por pantalla activada; identidad por ruta de dispositivo (`monitors.rs`). Perfiles de apariencia en `monitors.json` y preferencias de interfaz en `monitor-prefs.json`, migrados sin tocar `appearance.json`/`prefs.json`. Sección **Monitores** en Ajustes, activación **hover/clic** y ocultación independientes por pantalla. Nombres «Pantalla N · modelo» para distinguir monitores idénticos.
- Brillo: un deslizador por pantalla (`controls_brightness` / `controls_brightness_set({monitorId, level})`), DDC/CI con handle explícito y WMI por InstanceName; pantallas ambiguas se declaran no compatibles.
- Servicios compartidos (estantería, captura, recordatorios, controles, estadísticas) adaptados a varias ventanas; los recordatorios solo se presentan en una isla.
- Corrección importante: los `listen` de Tauri sin `target` reciben también eventos dirigidos a otras ventanas; `src/main.ts` los acota a su etiqueta (`eventTarget`). Sin esto, la tira de pantalla completa de un monitor aparecía en todos.
- Verificado (2 monitores reales 2560×1440, 100 %): ventanas y perfiles independientes tras reiniciar; clic frente a hover y borde oculto sin cruce; brillo DDC/CI leído y cambiado por separado (60→61 y restaurado); tira de pantalla completa solo en la pantalla afectada; `cargo test`: 72 correctas (antes de las últimas ediciones de `main.ts`/nombres, que solo se comprobaron compilando y en ejecución).
- No verificado: cierre/reactivación de una isla con la otra usando Controles/estadísticas (se dejó preparado, sin ejecutar), hotplug físico, DPI distintos, pantallas sin DDC/CI, arrastre de archivos entre islas, `capture_screen` (sigue capturando solo el monitor principal).
- Estado del usuario restaurado: solo la isla principal activa, 280×32, ocultación automática, sin blur, hover; la segunda pantalla queda desactivada (se activa en Ajustes → Monitores). Su perfil de pruebas (440 px, verde) permanece guardado.
- Pendiente sugerido: captura por monitor, revisar los 3 avisos de código no usado y hacer commit tras una prueba manual breve.
