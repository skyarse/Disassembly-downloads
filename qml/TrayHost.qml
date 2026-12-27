import QtQuick
import Qt.labs.platform as Platform
import net.skyarse.DownloadsTriage

Item {
    id: host
    property string mode: "manual"
    property string root: ""
    property bool configured: false
    property bool windowActive: false
    property bool noTray: false
    property bool windowBusy: false
    property bool confirmOnOpen: false
    property var strings: ({})
    readonly property bool lifecycleTest: Qt.application.arguments.includes("--tray-lifecycle-test")
    property int testOpens: 0

    function tr(key, args) {
        let text = (strings && strings[key] !== undefined) ? strings[key] : key
        if (args) {
            Object.keys(args).forEach(name => {
                text = text.split("{" + name + "}").join(String(args[name]))
            })
        }
        return text
    }

    function openQueue() {
        worker.watching(true)
        worker.showWindow(tray.available)
        windowActive = true
        noTray = !tray.available
    }
    function toggleMode() {
        if (worker.windowRunning()) worker.sendWindow('{"window_action":"toggle"}')
        else if (mode === "manual") {
            confirmOnOpen = true
            openQueue()
        } else {
            worker.request(JSON.stringify({op: "set_mode", mode: mode === "paused" ? "automatic" : "paused"}))
        }
    }
    Component.onCompleted: {
        if (Qt.application.arguments.includes("--background") && tray.available)
            worker.request('{"op":"tray_tick"}')
        else openQueue()
    }
    Backend {
        id: worker
        onFinished: {
            let reply = JSON.parse(response)
            if (reply.ipc_action === "show") {
                host.openQueue()
                return
            }
            if (reply.strings) host.strings = reply.strings
            if (reply.config) {
                host.mode = reply.config.mode
                host.root = reply.config.root
                host.configured = !reply.first_run
            }
            if (reply.operation === "tray_tick") {
                if (host.lifecycleTest && !worker.windowRunning()) console.log("TRAY_ONLY_TICK")
                return
            }
            if (worker.windowRunning()) {
                worker.sendWindow(response)
                if (reply.request_id != null) host.windowBusy = false
                if (host.confirmOnOpen && reply.operation === "init") {
                    host.confirmOnOpen = false
                    if (!reply.first_run) worker.sendWindow('{"window_action":"toggle"}')
                }
                if (host.lifecycleTest && reply.operation === "init") {
                    ++host.testOpens
                    console.log("TRAY_WINDOW_OPEN", host.testOpens)
                    if (host.testOpens > 10 && reply.history.some(entry => entry.source.endsWith("/tray-sort.png") && entry.state === "moved")) {
                        console.log("TRAY_REOPENED_WITH_HISTORY")
                        Qt.quit()
                    }
                }
            }
        }
    }
    Timer {
        interval: host.windowActive ? 50 : 1000
        running: true
        repeat: true
        onTriggered: {
            let command
            while (host.windowActive && (command = worker.readWindow()).length) {
                if (JSON.parse(command).request_id != null) host.windowBusy = true
                worker.request(command)
            }
            worker.poll()
            if (host.windowActive && !worker.windowRunning()) {
                host.windowActive = false
                host.windowBusy = false
                worker.watching(false)
                if (host.lifecycleTest) console.log("TRAY_WINDOW_UNLOADED", host.testOpens)
                if (host.noTray || (Qt.application.arguments.includes("--smoke-test") && !host.lifecycleTest))
                    Qt.quit()
            }
        }
    }
    Platform.SystemTrayIcon {
        id: tray
        visible: available
        icon.source: "qrc:/icons/app.svg"
        tooltip: host.tr("tray.tooltip", {
            name: Qt.application.displayName,
            mode: host.tr(host.mode === "automatic" ? "tray.mode.automatic" : host.mode === "paused" ? "tray.mode.paused" : "tray.mode.manual")
        })
        onActivated: function(reason) {
            if (reason !== Platform.SystemTrayIcon.Trigger && reason !== Platform.SystemTrayIcon.DoubleClick) return
            if (worker.windowRunning() && (!host.lifecycleTest || host.testOpens <= 10)) worker.sendWindow('{"window_action":"close"}')
            else host.openQueue()
        }
        menu: Platform.Menu {
            Platform.MenuItem { text: host.tr("tray.open_queue"); onTriggered: host.openQueue() }
            Platform.MenuItem { text: host.tr("tray.open_downloads"); enabled: host.configured; onTriggered: worker.request(JSON.stringify({op: "open_external", path: host.root})) }
            Platform.MenuSeparator {}
            Platform.MenuItem {
                text: host.tr(host.mode === "automatic" ? "tray.pause" : host.mode === "manual" ? "mode.btn.enable_auto" : "tray.resume")
                enabled: host.configured && (!host.windowBusy || host.mode === "automatic")
                onTriggered: host.toggleMode()
            }
            Platform.MenuSeparator {}
            Platform.MenuItem { text: host.tr("tray.quit"); onTriggered: Qt.quit() }
        }
    }
}
