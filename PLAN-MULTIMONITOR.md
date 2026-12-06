# Plan de personalización multimonitor

## Petición y criterios de aceptación
- Elegir uno, varios o todos los monitores conectados para mostrar una isla independiente.
- Configuración propia por pantalla: aspecto, dimensiones, desenfoque, ocultación, activación por clic o hover, retardos y preferencias de interfaz.
- Ejemplo obligatorio: pantalla A con cápsula siempre visible y apertura solo con clic; pantalla B oculta en el borde y apertura con hover. Ninguna debe abrir/cerrar/cambiar aspecto por las acciones de la otra.
- Brillo independiente de todas las pantallas compatibles, no solo la principal; nombre de pantalla y motivo cuando el hardware no admite control.
- Conservar perfiles de pantallas desconectadas y restaurarlos al reconectarlas. Pantalla completa evaluada por monitor.
- No duplicar servicios globales (GSMTC, portapapeles, estantería, recordatorios, audio, atajo de micrófono). Los datos compartidos siguen sincronizados.
- Mantener canvas 600×320 por isla, transparencia, desenfoque nativo recortado y animación reversible.

## Diseño y reparto de archivos
1. `src-tauri/src/monitors.rs`: inventario común de pantallas con identidad persistente de dispositivo, nombre, coordenadas, DPI y HMONITOR resuelto al operar. No usar posición/índice como identidad persistente.
2. `appearance.rs`, `desktop.rs`, `main.rs`, configuración/permisos Tauri: coordinador de ventanas y perfiles; una ventana `island-*` por pantalla activada; migración de appearance.json, reconciliación de conexiones y comandos resueltos por ventana invocante. Perfiles en monitors.json, incluida configuración de pantallas ausentes. Evitar duplicar una pantalla ausente sobre la principal.
3. `prefs.rs`, `src/prefs.ts`: preferencias de interfaz aisladas por perfil, migrando las preferencias existentes; eventos entre ventanas para cambios que lo requieran. Los servicios/datos de módulos siguen siendo globales.
4. `src/appearance.ts`, `src/main.ts`, `src/shell/settings.ts`: sección Monitores; identidad de la pantalla editada; activar varias islas; apertura clic/hover y ocultación independientes; eventos de región/pantalla completa dirigidos solo a su ventana.
5. `controls.rs`, `src/tabs/controls.ts`: inventario y acciones de brillo por monitor; vinculación WMI a la pantalla correcta; DDC/CI con RAII de handles; colas que no mezclen operaciones de pantallas distintas; estado/error por pantalla.
6. `shelf.rs`, `capture.rs`, `mic.rs`, `sysstats.rs`, `notifications.rs` y consumidores compartidos: retirar dependencias de ventana única, dirigir drag/drop a su isla, arrastre saliente desde ventana invocante y mantener suscripciones mientras cualquier isla las use.

## Contratos de integración
- `Monitor`: `{ id: string, name: string, device_name: string, primary: boolean, x: number, y: number, width: number, height: number, dpi: number }`; identidad estable derivada del dispositivo de Windows, no del orden de enumeración.
- `monitors::enumerate() -> Result<Vec<Monitor>, String>`; `monitors::handle(id: &str) -> Result<HMONITOR, String>`.
- `get_monitors() -> MonitorInfo[]`, donde MonitorInfo añade `enabled: boolean` y `window_label: string | null` a Monitor.
- `set_monitor_enabled({ monitorId: string, enabled: boolean }) -> MonitorInfo[]`; impedir dejar sin ninguna isla las pantallas conectadas. No modificar otros perfiles al activar/desactivar una pantalla.
- `get_window_context()` (ventana inyectada por Tauri) -> `{ monitor_id: string, monitor_name: string }`.
- `get_appearance`, `set_appearance`, `set_surface_mode`, `set_blur_bounds`, `get_strip`: conservan nombres/payload salvo Appearance; operan exclusivamente sobre la ventana invocante.
- `Appearance`: dimensiones/color/blur/font/auto_hide/fullscreen más `activation: 'hover' | 'click'`; retirar el campo numérico monitor, que queda sustituido por la identidad del perfil.
- `desktop::monitor_id_for_window(app, label) -> Result<String, String>` para el almacenamiento de preferencias y otras integraciones.
- `get_prefs`, `set_pref`: resueltos por ventana invocante y almacenamiento independiente por monitor. Migrar el mapa existente al crear un perfil por primera vez.
- `controls_brightness() -> BrightnessState[]`; `controls_brightness_set({ monitorId: string, level: number }) -> BrightnessState`; cada estado añade `monitor_id`, `name`, `primary` a available/level/reason/source. Errores/desconexiones nunca deben operar sobre otra pantalla.
- Eventos `monitors-changed` globales, `island-collapsed`/`island-strip` dirigidos a ventana, datos de módulos globales; eventos de drag/drop dirigidos a su isla.

## Verificación prevista
- Compilación completa una vez integrados los cambios; reparar contratos y ejecutar pruebas de migración/identidad/aislamiento y precedencia relevantes.
- Smoke nativo: inventario real, activar/desactivar ventanas, perfiles distintos, clic frente a hover, ocultación, reinicio y funcionamiento del blur.
- Probar cambios de brillo pequeños por pantalla compatible y restaurar el valor anterior. Si una pantalla no admite control, comprobar el estado de no compatible y que no cambie otra pantalla.
- Hotplug físico, DPI distintos o hardware no accesible: registrar límite concreto sin afirmar verificación.

## Estado de ejecución
- Implementados todos los componentes del diseño: coordinador de ventanas, inventario estable, perfiles/migración, preferencias aisladas, interfaz Monitores, clic/hover, brillo por destino y adaptación de servicios compartidos.
- Primera compilación integrada correcta y `cargo test --manifest-path src-tauri/Cargo.toml`: 72 pruebas correctas. Corregidos durante integración un llamador antiguo de avisos y accesos no alineados a estructuras empaquetadas de DXVA2.
- Smoke ya observado: dos ventanas reales 600×320 en sus pantallas, perfiles/acentos distintos, principal visible con clic y secundaria oculta con hover; el hover no abre la principal y abrir la secundaria no cierra la principal.
- Brillo DDC/CI real: ambas pantallas partían de 60; se cambió cada una a 61 por separado, leyendo de nuevo ambas y comprobando que la otra seguía en 60. Restauradas las dos a 60.
- Pruebas restantes en curso: reinicio con perfiles distintos, gestión desde Ajustes, cierre/recreación de ventanas, brillo desde el deslizador y pantalla completa aislada. CONTINUIDAD.md recogerá el resultado final.
- Entorno: dos pantallas reales 2560×1440, DISPLAY1 principal en (0,0) y DISPLAY2 en (2560,0), escala 100 %. WMI no expone paneles internos; no se ha probado hotplug físico ni otros DPI.
