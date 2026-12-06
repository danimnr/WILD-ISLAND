# Wild Island

Island personal para Windows 11, inspirada visualmente en Bloom e implementada desde cero. No sustituye ni modifica la barra de tareas.

## Uso

- La cápsula aparece inicialmente en el monitor principal. En **⋯ → Ajustes → Monitores** puedes activarla en una, varias o todas las pantallas. Los números de pantalla distinguen incluso dos monitores del mismo modelo.
- Cada isla tiene sus propios ajustes de aspecto, tamaño, animación y comportamiento. La cabecera indica qué pantalla estás editando; configura cada una desde su propia isla.
- En **Comportamiento → Abrir la isla**, elige **Al pasar el ratón** o **Con un clic**. El modo clic no se despliega por hover y se pliega con el botón de flecha de la cabecera o Escape. **Ocultar en el borde** es independiente: en modo clic, acercar el ratón revela la cápsula sin abrir el panel.
- Para cambiar las proporciones compactas: **⋯ → Ajustes → Tamaño**. Ajusta **Ancho** (280–560 px) y **Alto** (32–64 px); se guardan al soltar el control. **Restablecer** recupera 380×42. La vista en miniatura mantiene la proporción real.
- La vista compacta muestra la hora (opcionalmente la fecha). Al desplegar aparece una barra de pestañas: Inicio, Música, Portapapeles, Estantería, Recordatorios, Widgets, Controles, Herramientas y Avisos.
- Arrastra archivos a la isla (se abre sola en la Estantería) y vuélvelos a arrastrar a cualquier carpeta o aplicación.
- Ajustes (menú de tres puntos): Aspecto, Tamaño, Comportamiento, Funciones y Monitores. Los perfiles de pantallas desconectadas se conservan para recuperarlos al volver a conectarlas; siempre debe quedar una isla activa en las pantallas conectadas.
- En **Controles**, cada pantalla tiene su propio deslizador de brillo cuando Windows permite controlarla mediante DDC/CI o WMI. Los monitores incompatibles muestran el motivo; no se simula el brillo con una capa oscura.
- Música, portapapeles, estantería y recordatorios comparten datos entre islas; la configuración de presentación es independiente. Los recordatorios solo se presentan con sonido en una isla, no en todas a la vez.
- Ctrl+Alt+M silencia todos los micrófonos.

Abre `iniciar.cmd` para lanzar el binario release. Si aún no existe, el lanzador instala las dependencias y lo compila; esa primera vez requiere las herramientas de desarrollo indicadas abajo.

## Ejecutar

Binario local tras compilar:

```text
src-tauri\target\release\wild-island.exe
```

No necesita servidor de desarrollo para ejecutar ese binario. Mantén una sola instancia abierta. No se ha añadido instalador, firma digital ni inicio automático. La compilación local no está firmada; Windows puede advertir sobre reputación, lo que no equivale por sí solo a un diagnóstico de seguridad.

## Desarrollo

Requisitos: Windows 11, Node.js LTS, Rust con destino MSVC, herramientas C++ y Windows SDK de Visual Studio, y WebView2 Runtime.

```powershell
npm.cmd ci
npm.cmd run tauri dev
```

`iniciar.cmd` ejecuta la compilación release, no el servidor de desarrollo. La primera compilación descarga dependencias y necesita Internet; la aplicación no incorpora consultas a servicios externos.

Compilación de producción sin instalador:

```powershell
npm.cmd run tauri build -- --no-bundle
```

`npm.cmd run build` solo comprueba TypeScript y genera la interfaz. No verifica el backend ni crea la aplicación Windows. `npm.cmd run dev` muestra una vista previa sin conexión nativa; no inventa música ni batería.

## Diseño técnico

- Tauri 2 + Rust + TypeScript/CSS sin framework.
- Música mediante GSMTC y eventos de Windows, sin sondeo musical.
- Operaciones del proveedor multimedia en hilo MTA dedicado, fuera del hilo UI.
- Batería cada 30 segundos; detección de pantalla completa cada 750 ms.
- Reloj alineado al siguiente minuto; sin bucle de renderizado continuo.
- Sin fuentes remotas, administrador, hooks globales, ejecución de comandos desde la interfaz ni modificación del shell.
- CSP restringida a recursos locales, IPC y portadas raster como datos; carátulas limitadas a 2 MiB.
- Canvas nativo fijo de 600×320 lógicos por isla. Las ventanas y su desenfoque se crean por pantalla; el hover o clic anima la superficie CSS sin redimensionar el viewport. La región Win32 ajusta el recorte/interacción y la geometría del desenfoque se sincroniza solo durante las transiciones.
- Desenfoque del escritorio mediante `Windows.UI.Composition.CreateHostBackdropBrush`, por debajo de WebView2 y recortado a la silueta de la isla. No usa capturas de pantalla ni `backdrop-filter` de CSS. Requiere los efectos de transparencia de Windows habilitados; la vista previa web no reproduce este efecto nativo.
- Identidad de pantalla mediante la ruta de dispositivo de Windows, no por el índice de enumeración. Perfiles de apariencia en `monitors.json` y preferencias de interfaz en `monitor-prefs.json`, migrados de los archivos anteriores sin sobrescribirlos.

Con el color predeterminado y el desenfoque desactivado, la superficie y sus hombros son negro puro `#000000`, sin iluminación gris interna; el resto es transparente. Al activar el desenfoque, el color se vuelve translúcido sobre el escritorio desenfocado. La apertura y el cierre se pueden invertir sin reiniciar la geometría. Las animaciones se desactivan con la preferencia del sistema de movimiento reducido. La memoria real incluye los procesos WebView2; el tamaño del JavaScript no es una medida de consumo.

## Continuidad

Consultar [CONTINUIDAD.md](CONTINUIDAD.md) antes de modificar el proyecto y [PLAN-MULTIMONITOR.md](PLAN-MULTIMONITOR.md) para el diseño y los contratos multimonitor. `package-lock.json` y `src-tauri/Cargo.lock` fijan las dependencias resueltas; deben conservarse.
