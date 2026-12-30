import QtQuick
import QtQuick.Controls
import QtQuick.Layouts
import QtQuick.Dialogs
import Qt.labs.folderlistmodel // Needed so linuxdeploy-plugin-qt bundles FolderDialog/FileDialog fallback
import net.skyarse.DownloadsTriage

ApplicationWindow {
    id: window
    width: 1180
    height: 800
    minimumWidth: 880
    minimumHeight: 640
    readonly property bool trayAvailable: Qt.application.arguments.includes("--has-tray")
    property int requestSequence: 0
    WindowLink {
        id: backend
        onReceived: {
            let reply = JSON.parse(response)
            switch (reply.window_action) {
            case "show": window.showQueue(); break
            case "close": window.close(); break
            case "toggle":
                if (mode === "automatic") setMode("paused")
                else { window.showQueue(); requestAutomatic() }
                break
            case "quit": Qt.quit(); break
            default: window.receive(reply); break
            }
        }
    }
    Timer { interval: 50; running: true; repeat: true; onTriggered: backend.poll() }
    function unloadClosedWindow() {
        if (!visible && canUnload) Qt.quit()
    }
    readonly property bool anyDialogOpen: ruleDialog.visible || categoryDialog.visible || exclusionDialog.visible || moveConfirm.visible || trashConfirm.visible || deleteConfirm.visible || undoDialog.visible || aboutDialog.visible || folders.visible || importFile.visible || exportFile.visible || autoConfirm.visible || importConfirm.visible || duplicateDialog.visible
    readonly property bool canUnload: !busy && !rootDirty && !anyDialogOpen && Object.keys(selected).length === 0 && Object.keys(destinations).length === 0
    onCanUnloadChanged: if (!visible && canUnload) Qt.callLater(window.unloadClosedWindow)
    visible: true
    title: Qt.application.displayName
    font.family: "Sans Serif"
    font.pixelSize: 14
    property var strings: ({})
    property var appState: ({queue: [], history: [], matches: [], first_run: true})
    property var config: ({root: "", root_automatic: true, sources: [], only_new: false, categories: [], rules: [], exclusions: [], mode: "manual", theme: "system", language: "system", autostart: false, rename_numeric_from_page: true})
    property var queueData: []
    property var historyData: []
    property string lastConfigJson: ""
    property string lastQueueJson: ""
    property string lastHistoryJson: ""
    property bool busy: false
    property int pendingRequest: -1
    property string pendingOperation: ""
    property int receivedReplies: 0
    property var selected: ({})
    property var destinations: ({})
    property string folderPurpose: ""
    property string folderToken: ""
    property var movePlan: null
    property var trashRows: []
    property var bundleRows: []
    property var duplicatePaths: []
    property var undoRequest: null
    property var deleteRequest: null
    property var pendingDecision: null
    property string queueSort: "name"
    property bool rootDirty: false
    property int rootSaveRequest: -1
    property string notice: tr("notice.loading")
    property string themeChoice: "system"
    property string languageChoice: "system"
    readonly property string mode: config.mode || "manual"
    readonly property bool dark: themeChoice === "dark" || (themeChoice === "system" && window.palette.window.hslLightness < 0.5)
    readonly property color canvasColor: dark ? "#171412" : "#f6f4f0"
    readonly property color cardColor: dark ? "#211d1a" : "#ffffff"
    readonly property color sideColor: dark ? "#1c1815" : "#f1ede6"
    readonly property color ink: dark ? "#f5f0ea" : "#29231d"
    readonly property color muted: dark ? "#b1a497" : "#807366"
    readonly property color lineColor: dark ? "#3c332b" : "#e7e0d7"
    readonly property color accent: dark ? "#fbbf24" : "#f4a20b"
    readonly property color accentWash: dark ? "#46331b" : "#fff0cf"
    readonly property color danger: dark ? "#ff9c8f" : "#b6483c"
    readonly property color success: dark ? "#80c79f" : "#3c8060"
    readonly property var pageTitles: [tr("page.title.queue"), tr("page.title.rules"), tr("page.title.categories"), tr("page.title.history"), tr("page.title.settings")]
    readonly property var pageHints: [tr("page.hint.queue"), tr("page.hint.rules"), tr("page.hint.categories"), tr("page.hint.history"), tr("page.hint.settings")]
    readonly property var additionalSources: config.sources || []
    readonly property var sourcePaths: [config.root].concat(additionalSources.map(source => source.path))
    readonly property bool hasError: !!appState.error || !!(appState.source_errors || []).length
    readonly property var queueRows: (queueData || []).filter(row => mode !== "automatic" || !isAutomaticCandidate(row))
    readonly property var visibleQueueRows: {
        let query = queueFilter ? queueFilter.text.trim().toLowerCase() : ""
        let rows = queueRows.filter(row => {
            if (!query) return true
            return (String(row.name || "") + " " + String(row.planned_name || "") + " " + String(row.origin_host || "") + " " + String(row.destination || "")).toLowerCase().includes(query)
        }).slice()
        if (queueSort === "size") rows.sort((a, b) => (b.size || 0) - (a.size || 0))
        else if (queueSort === "newest") rows.sort((a, b) => (b.mtime || 0) - (a.mtime || 0))
        else rows.sort((a, b) => String(a.name || "").localeCompare(String(b.name || "")))
        return rows
    }
    readonly property var readyQueueRows: visibleQueueRows.filter(row => row.ready)
    readonly property var selectedRows: readyQueueRows.filter(row => selected[row.id])
    onReadyQueueRowsChanged: selected = keepValid(selected, readyQueueRows)
    readonly property int waitingCount: mode === "automatic" ? automaticCandidates.length : 0
    readonly property var automaticCandidates: (queueData || []).filter(isAutomaticCandidate)
    readonly property var historyRows: (historyData || []).filter(entry => {
        let query = historyFilter.text.trim().toLowerCase()
        return !query || (entry.source + " " + entry.destination).toLowerCase().includes(query)
    })

    function isAutomaticCandidate(row) { return row.automatic && row.action === "move" && !row.manual_only && !row.blocked }
    function destinationPath(root, folder) {
        return folder.startsWith("/") ? folder : (root.endsWith("/") ? root : root + "/") + folder
    }
    function updateSource(index, key, value) {
        let edited = copy(config)
        if (index < 0) edited[key] = value
        else edited.sources[index][key] = value
        saveConfig(edited)
    }

    QtObject { id: tabs; property int currentIndex: 0 }
    function send(command) {
        if (busy) return false
        command.request_id = ++window.requestSequence
        pendingRequest = command.request_id
        pendingOperation = command.op
        busy = true
        backend.request(JSON.stringify(command))
        return true
    }
    function showQueue() { tabs.currentIndex = 0; window.show(); window.raise(); window.requestActivate() }
    function setMode(value) {
        if (busy && value !== "automatic") {
            let command = {op: "set_mode", mode: value, request_id: ++window.requestSequence}
            if (pendingOperation === "test") ruleDialog.awaitingTest = false
            pendingRequest = command.request_id
            pendingOperation = command.op
            pendingDecision = null
            backend.request(JSON.stringify(command))
        } else send({op: "set_mode", mode: value})
    }
    function openExternalUrl(url) {
        if (url) backend.request(JSON.stringify({op: "open_external", url: url}))
    }
    function openExternalPath(path) {
        if (path) backend.request(JSON.stringify({op: "open_external", path: path}))
    }
    function revealFile(path) {
        if (path) backend.request(JSON.stringify({op: "reveal_file", path: path}))
    }
    function dismissError() {
        appState = Object.assign({}, appState, {error: "", source_errors: []})
        notice = appState.first_run ? tr("notice.first_run") : tr("notice.saved_locally")
    }
    function selectAllReady() {
        let next = ({})
        readyQueueRows.forEach(row => { next[row.id] = true })
        selected = next
    }
    function confirmDelete(label, actionFn) {
        deleteRequest = {label: label, run: actionFn}
        deleteConfirm.open()
    }
    function requestAutomatic() {
        if (mode === "paused") setMode("automatic")
        else autoConfirm.open()
    }
    function tr(key, args) {
        let text = (strings && strings[key] !== undefined) ? strings[key] : key
        if (args) {
            Object.keys(args).forEach(name => {
                text = text.split("{" + name + "}").join(String(args[name]))
            })
        }
        return text
    }
    function setTheme(value) {
        themeChoice = value
        send({op: "set_theme", theme: value})
    }
    function setLanguage(value) {
        languageChoice = value
        send({op: "set_language", language: value})
    }
    function basename(path) { return String(path || "").split("/").filter(part => part.length).pop() || tr("app.folder_not_selected") }
    function sizeLabel(size) {
        if (size <= 0) return tr("app.size_bytes", {value: 0})
        if (size < 1024) return tr("app.size_bytes", {value: size})
        if (size < 1048576) return tr("app.size_kb", {value: Math.round(size / 1024)})
        if (size < 1073741824) return tr("app.size_mb", {value: (size / 1048576).toFixed(1)})
        return tr("app.size_gb", {value: (size / 1073741824).toFixed(2)})
    }
    function fileBadge(row) {
        if (row.directory) return "DIR"
        let name = String(row.name || "")
        let dot = name.lastIndexOf(".")
        if (dot <= 0 || dot === name.length - 1) return "FILE"
        return name.slice(dot + 1).slice(0, 4).toUpperCase()
    }
    function formatTimestamp(raw) {
        let text = String(raw || "")
        if (!text) return ""
        let iso = text.includes("T") ? text : text.replace(" ", "T") + "Z"
        let date = new Date(iso)
        return isNaN(date.getTime()) ? text + " UTC" : date.toLocaleString()
    }
    function keepValid(values, rows) {
        let result = {}, ids = new Set(rows.map(row => row.id)), changed = false
        Object.keys(values).forEach(id => {
            if (ids.has(id)) result[id] = values[id]
            else changed = true
        })
        return changed ? result : values
    }
    function copy(value) { return JSON.parse(JSON.stringify(value)) }
    function saveConfig(value, confirmRoot) {
        value.theme = themeChoice
        value.language = languageChoice
        if (send({op: "save", config: value, confirm_root: !!confirmRoot}) && confirmRoot)
            rootSaveRequest = pendingRequest
    }
    function localPath(url) { return decodeURIComponent(url.toString().replace(/^file:\/\//, "")) }
    function folderUrl(path) { return "file://" + path.split("/").map(encodeURIComponent).join("/") }
    function chosenCategory(row) {
        let selection = destinations[row.id]
        if (selection === undefined) return row.category_id || row.categoryId
        return selection.categoryId
    }
    function target(row) {
        let selection = destinations[row.id]
        if (selection === undefined) return row.destination
        if (selection.path !== undefined) return selection.path
        let category = config.categories.find(c => c.id === selection.categoryId)
        return category ? category.folder : ""
    }
    function setDestination(id, selection) {
        let value = copy(destinations)
        value[id] = selection
        destinations = value
    }
    function select(row, checked) {
        let value = copy(selected)
        if (checked) value[row.id] = true
        else delete value[row.id]
        selected = value
    }
    function chooseFolder(purpose, token, root) {
        folderPurpose = purpose
        folderToken = token || ""
        folders.currentFolder = folderUrl(root || config.root || "/")
        folders.open()
    }
    function confirmMove(rows, folder) {
        if (!rows.length || rows.some(row => !row.ready)) { notice = tr("notice.select_ready"); return }
        let items = rows.map(row => ({id: row.id, folder: folder || target(row)}))
        if (items.some(row => !row.folder)) { notice = tr("notice.select_destination"); return }
        send({op: "plan_move", items: items, bundle: !!folder})
    }
    function requestTrash(rows) {
        if (!rows.length || rows.some(row => !row.ready)) { notice = tr("notice.select_ready"); return }
        trashRows = rows
        trashConfirm.open()
    }
    function editRule(index, row) {
        ruleDialog.ruleIndex = index
        ruleDialog.tested = index >= 0 && !!row && (!row.source || sourcePaths.includes(row.source))
        ruleDialog.awaitingTest = false
        ruleDialog.matchesText = ""
        ruleName.text = row ? row.name : ""
        extensions.text = row ? row.condition.extensions.join(", ") : ""
        pattern.text = row ? row.condition.pattern : ""
        ruleDomain.text = row && row.condition.domain ? row.condition.domain : ""
        ruleCategory.currentIndex = row ? Math.max(0, config.categories.findIndex(c => c.id === row.category_id)) : 0
        ruleDialog.selectedCategoryId = config.categories[ruleCategory.currentIndex] ? config.categories[ruleCategory.currentIndex].id : ""
        ruleAction.currentIndex = row && row.action === "suggest" ? 1 : 0
        ruleActive.checked = row ? row.active : true
        ruleSeasons.checked = !!(row && row.seasons)
        let paths = [""].concat(sourcePaths.filter(path => path.length))
        let scope = row && row.source ? row.source : ""
        if (!paths.includes(scope)) paths.push(scope)
        ruleDialog.scopePaths = paths
        ruleScope.currentIndex = paths.indexOf(scope)
        ruleDialog.ruleId = row ? row.id : "rule-" + Date.now()
        ruleDialog.open()
    }
    function conditionFromEditor() {
        return {extensions: extensions.text.split(/[,;\s]+/).map(x => x.replace(/^\./, "").toLowerCase()).filter(x => x.length), pattern: pattern.text, domain: ruleDomain.text.trim().toLowerCase()}
    }
    function fileExtensionForRule(name) {
        let text = String(name || "")
        let lower = text.toLowerCase()
        for (let compound of ["tar.gz", "tar.xz", "tar.zst", "tar.bz2", "tar.lz", "tar.lz4", "tar.br"]) {
            if (lower.endsWith("." + compound) && text.length > compound.length + 1) return compound
        }
        let dot = text.lastIndexOf(".")
        if (dot > 0 && dot < text.length - 1) return text.slice(dot + 1).toLowerCase()
        return ""
    }
    function ruleFromDecision(row) {
        let folder = target(row)
        let source = row.source || config.root
        let explicitCatId = chosenCategory(row)
        let category = config.categories.find(c => explicitCatId ? c.id === explicitCatId : c.folder === folder)
        if (!category) {
            let categoryId = "category-" + Date.now()
            pendingDecision = {name: row.name, destination: folder, source: source, origin_host: row.origin_host || "", categoryId: categoryId}
            categoryDialog.categoryIndex = -1
            categoryDialog.categoryId = categoryId
            categoryName.text = basename(folder)
            categoryFolder.text = folder
            categoryDialog.open()
            return
        }
        editRule(-1, null)
        let ext = fileExtensionForRule(row.name)
        let host = String(row.origin_host || "").trim().toLowerCase()
        if (ext || host) {
            extensions.text = ext
            ruleDomain.text = host
            pattern.text = ""
            ruleName.text = host && ext ? (host + " · ." + ext) : (ext ? (category.name + " · ." + ext) : host)
        } else {
            ruleName.text = row.name
            pattern.text = row.name.replace(/([*?[\]{}\\])/g, "\\$1")
        }
        ruleCategory.currentIndex = config.categories.findIndex(c => c.id === category.id)
        ruleDialog.selectedCategoryId = category.id
        if (additionalSources.length) ruleScope.currentIndex = ruleDialog.scopePaths.indexOf(source)
    }
    function stateName(value) {
        return ({
            moved: tr("state.moved"),
            undone: tr("state.undone"),
            planned: tr("state.planned"),
            undo_planned: tr("state.undo_planned"),
            needs_review: tr("state.needs_review"),
            error: tr("state.error")
        })[value] || value
    }


    component Copy: Label {
        color: window.ink
        textFormat: Text.PlainText
        font.pixelSize: 14
        Layout.minimumWidth: 0
    }
    component Small: Copy { color: window.muted; font.pixelSize: 12; wrapMode: Text.Wrap }
    component Heading: Copy { font.pixelSize: 16; font.bold: true }
    component ActionButton: Button {
        id: control
        property bool primary: false
        property bool destructive: false
        property bool compact: false
        implicitHeight: 40
        implicitWidth: Math.max(compact ? 40 : 96, contentItem.implicitWidth + 32)
        leftPadding: 16
        rightPadding: 16
        opacity: enabled ? 1 : 0.45
        font.pixelSize: 14
        activeFocusOnTab: true
        contentItem: Copy {
            text: control.text
            color: control.primary ? "#302111" : (control.destructive ? window.danger : window.ink)
            font.pixelSize: 14
            font.bold: control.primary
            horizontalAlignment: Text.AlignHCenter
            verticalAlignment: Text.AlignVCenter
        }
        background: Rectangle {
            radius: 8
            color: control.primary ? (control.down ? "#dd9005" : window.accent) : (control.hovered || control.down ? window.sideColor : window.cardColor)
            border.color: control.activeFocus ? window.accent : (control.primary ? "transparent" : window.lineColor)
            border.width: control.activeFocus ? 2 : 1
        }
    }
    component Input: TextField {
        id: control
        implicitHeight: 42
        implicitWidth: 220
        leftPadding: 12
        rightPadding: 12
        color: window.ink
        placeholderTextColor: window.muted
        selectionColor: window.accent
        selectedTextColor: "#302111"
        font.pixelSize: 14
        opacity: enabled ? 1 : 0.55
        background: Rectangle {
            radius: 8
            color: control.enabled ? window.cardColor : window.canvasColor
            border.color: control.activeFocus ? window.accent : window.lineColor
            border.width: control.activeFocus ? 2 : 1
        }
    }
    component Memo: TextArea {
        id: control
        padding: 12
        color: window.ink
        placeholderTextColor: window.muted
        selectionColor: window.accent
        selectedTextColor: "#302111"
        wrapMode: TextEdit.Wrap
        textFormat: TextEdit.PlainText
        font.pixelSize: 13
        background: Rectangle { radius: 8; color: window.canvasColor; border.color: control.activeFocus ? window.accent : window.lineColor }
    }
    component Select: ComboBox {
        id: control
        implicitHeight: 42
        implicitWidth: 210
        leftPadding: 12
        rightPadding: 32
        opacity: enabled ? 1 : 0.5
        contentItem: Copy { text: control.displayText; elide: Text.ElideRight; verticalAlignment: Text.AlignVCenter }
        indicator: Copy { text: "⌄"; color: window.muted; font.pixelSize: 18; x: control.width - 25; y: (control.height - height) / 2 }
        background: Rectangle { radius: 8; color: window.cardColor; border.color: control.activeFocus ? window.accent : window.lineColor; border.width: control.activeFocus ? 2 : 1 }
        delegate: Component { ItemDelegate {
            id: option
            required property var modelData
            required property int index
            width: optionsList.width - (optionsBar.visible ? optionsBar.width + 4 : 0)
            height: 38
            text: control.textRole ? modelData[control.textRole] : String(modelData)
            highlighted: control.highlightedIndex === index
            contentItem: Copy { text: option.text; elide: Text.ElideRight; verticalAlignment: Text.AlignVCenter }
            background: Rectangle { radius: 6; color: option.highlighted || option.hovered ? window.accentWash : "transparent" }
        } }
        popup: Popup {
            y: control.height + 5
            width: control.width
            margins: 12
            padding: 6
            implicitHeight: Math.min(contentItem.implicitHeight + topPadding + bottomPadding, 392, window.height - 2 * margins)
            background: Rectangle { radius: 10; color: window.cardColor; border.color: window.lineColor }
            contentItem: ListView {
                id: optionsList
                clip: true
                implicitHeight: Math.max(contentHeight, control.count * 38)
                model: control.popup.visible ? control.delegateModel : null
                currentIndex: control.highlightedIndex
                ScrollBar.vertical: ScrollBar {
                    id: optionsBar
                    visible: optionsList.contentHeight > optionsList.height + 1
                    policy: visible ? ScrollBar.AlwaysOn : ScrollBar.AlwaysOff
                }
            }
        }
    }
    component Check: CheckBox {
        id: control
        implicitHeight: 32
        implicitWidth: text.length ? contentItem.implicitWidth + 30 : 22
        spacing: 8
        opacity: enabled ? 1 : 0.5
        indicator: Rectangle {
            x: 0
            y: (control.height - height) / 2
            width: 19
            height: 19
            radius: 5
            color: control.checked ? window.accent : window.cardColor
            border.color: control.activeFocus ? window.accent : window.lineColor
            border.width: control.activeFocus ? 2 : 1
            Copy { anchors.centerIn: parent; text: "✓"; visible: control.checked; color: "#302111"; font.pixelSize: 14; font.bold: true }
        }
        contentItem: Copy { text: control.text; leftPadding: 28; verticalAlignment: Text.AlignVCenter }
    }
    component Card: Control {
        id: control
        padding: 20
        implicitHeight: column.implicitHeight + topPadding + bottomPadding
        default property alias body: column.data
        contentItem: ColumnLayout { id: column; spacing: 14 }
        background: Rectangle { radius: 13; color: window.cardColor; border.color: window.lineColor }
    }
    component Sheet: Dialog {
        id: control
        default property alias body: sheetBody.data
        parent: Overlay.overlay
        anchors.centerIn: parent
        modal: true
        width: Math.min(window.width - 64, 650)
        padding: 24
        closePolicy: Popup.CloseOnEscape
        background: Rectangle { radius: 16; color: window.cardColor; border.color: window.lineColor }
        header: Heading { text: control.title; font.pixelSize: 21; padding: 24; bottomPadding: 8 }
        contentItem: ScrollView {
            id: sheetScroll
            implicitWidth: 0
            clip: true
            contentWidth: availableWidth
            implicitHeight: Math.min(sheetBody.implicitHeight, window.height - control.header.implicitHeight - control.topPadding - control.bottomPadding - 32)
            Column { id: sheetBody; width: sheetScroll.availableWidth }
        }
        Overlay.modal: Rectangle { color: window.dark ? "#aa000000" : "#663b3124" }
    }
    component Tag: Rectangle {
        property alias text: label.text
        property color textColor: window.muted
        property color fill: window.sideColor
        implicitWidth: label.implicitWidth + 20
        implicitHeight: 28
        radius: 14
        color: fill
        Copy { id: label; anchors.centerIn: parent; color: parent.textColor; font.pixelSize: 12 }
    }
    component LineIcon: Canvas {
        id: icon
        property string symbol: "folder"
        property color ink: window.muted
        implicitWidth: 22
        implicitHeight: 22
        onSymbolChanged: requestPaint()
        onInkChanged: requestPaint()
        onPaint: {
            let c = getContext("2d")
            c.reset(); c.scale(width / 24, height / 24); c.strokeStyle = ink; c.lineWidth = 1.7; c.lineJoin = "round"; c.lineCap = "round"
            let lines = {
                folder: [[3,6,10,6,12,9,21,9,21,20,3,20,3,6]],
                queue: [[4,4,20,4,20,20,4,20,4,4],[8,9,16,9],[8,14,13,14]],
                rules: [[9,5,20,5],[9,12,20,12],[9,19,20,19],[3,5,4,6,6,3],[3,12,4,13,6,10],[3,19,4,20,6,17]],
                history: [[3,5,3,10,8,10],[12,7,12,13,16,15]],
                settings: [[4,6,20,6],[4,12,20,12],[4,18,20,18],[9,3,9,9],[16,9,16,15],[8,15,8,21]],
                download: [[12,3,12,15],[7,10,12,15,17,10],[4,17,4,21,20,21,20,17]]
            }
            if (symbol === "history") { c.beginPath(); c.arc(12,12,9,-2.5,2.5); c.stroke() }
            ;(lines[symbol] || lines.folder).forEach(path => { c.beginPath();c.moveTo(path[0],path[1]);for(let i=2;i<path.length;i+=2)c.lineTo(path[i],path[i+1]);c.stroke() })
        }
    }

    function receive(response) {
        receivedReplies += 1
        let wasFirstRun = !!appState.first_run
        let hadError = hasError
        let requested = response.request_id === pendingRequest
        let isTick = response.operation === "tick"
        if (requested) { busy = false; pendingOperation = "" }
        if (response.strings) window.strings = response.strings
        if (response.config) {
            let previousError = appState.error || ""
            window.appState = isTick && !response.error && !response.message && previousError
                ? Object.assign({}, response, {error: previousError})
                : response
            let configJson = JSON.stringify(response.config)
            if (configJson !== lastConfigJson) {
                lastConfigJson = configJson
                window.config = response.config
                if (ruleDialog.visible && ruleDialog.selectedCategoryId) {
                    let restoredIndex = response.config.categories.findIndex(c => c.id === ruleDialog.selectedCategoryId)
                    if (restoredIndex >= 0) ruleCategory.currentIndex = restoredIndex
                }
            }
            let queueJson = JSON.stringify(response.queue || [])
            if (queueJson !== lastQueueJson) {
                lastQueueJson = queueJson
                queueData = response.queue || []
            }
            let historyJson = JSON.stringify(response.history || [])
            if (historyJson !== lastHistoryJson) {
                lastHistoryJson = historyJson
                historyData = response.history || []
            }
            if (!rootDirty || (requested && !response.error && (response.request_id === rootSaveRequest || response.operation === "import"))) {
                rootField.text = response.config.root
                rootDirty = false
            }
            themeChoice = response.config.theme || "system"
            languageChoice = response.config.language || "system"
            destinations = response.operation === "import" && !response.error ? {} : keepValid(destinations, response.queue || [])
        }
        if (response.error) notice = response.error
        else if (response.source_errors && response.source_errors.length) notice = tr("notice.check_failed", {errors: response.source_errors.join("; ")})
        else if (response.message) notice = response.message
        else if (requested || (hadError && !isTick)) notice = response.first_run ? tr("notice.first_run") : tr("notice.saved_locally")
        if (requested && response.operation === "test") {
            ruleDialog.awaitingTest = false
            if (ruleDialog.visible) {
                ruleDialog.tested = !response.error
                ruleDialog.matchesText = response.error || (response.matches.length ? response.matches.join("\n") : tr("rule_dialog.no_matches"))
            }
        }
        if (response.first_run) tabs.currentIndex = 4
        else if (wasFirstRun) tabs.currentIndex = 0
        if (requested && !response.error && response.operation === "plan_move") {
            movePlan = response.plan
            moveConfirm.open()
        }
        if (requested && !response.error && response.operation === "find_duplicates") {
            duplicatePaths = response.duplicates || []
            duplicateDialog.open()
        }
        if (pendingDecision && !categoryDialog.visible && requested && response.operation === "save") {
            let decision = pendingDecision
            pendingDecision = null
            if (!response.error) ruleFromDecision(decision)
        }
    }
    Component.onCompleted: {
        let args = Qt.application.arguments
        let widthIndex = args.indexOf("--test-width")
        if (widthIndex >= 0) window.width = Number(args[widthIndex + 1])
        let heightIndex = args.indexOf("--test-height")
        if (heightIndex >= 0) window.height = Number(args[heightIndex + 1])
        send({op: "init"})
    }
    onClosing: function(event) {
        if (window.trayAvailable) {
            event.accepted = false
            hide()
            Qt.callLater(window.unloadClosedWindow)
        } else Qt.quit()
    }
    FolderDialog {
        id: folders
        title: ({
            root: tr("dialog.folder.root"),
            source: tr("dialog.folder.source"),
            duplicates: tr("dialog.folder.duplicates"),
            directory: tr("dialog.folder.directory"),
            bundle: tr("dialog.folder.bundle")
        })[folderPurpose] || tr("dialog.folder.default")
        onAccepted: {
            let path = localPath(selectedFolder)
            if (folderPurpose === "root") { rootField.text = path; rootDirty = true }
            else if (folderPurpose === "source") {
                let value = copy(config)
                value.sources.push({path: path, automatic: false, only_new: false})
                saveConfig(value)
            }
            else if (folderPurpose === "category") { categoryFolder.text = path; categoryDialog.rebind = true }
            else if (folderPurpose === "directory") send({op: "add_directory", path: path})
            else if (folderPurpose === "duplicates") send({op: "find_duplicates", path: path, id: folderToken})
            else if (folderPurpose === "bundle") confirmMove(bundleRows, path)
            else setDestination(folderToken, {path: path})
        }
    }
    FileDialog { id: importFile; title: tr("dialog.import.title"); nameFilters: [tr("dialog.json_filter")]; onAccepted: importConfirm.open() }
    FileDialog { id: exportFile; title: tr("dialog.export.title"); fileMode: FileDialog.SaveFile; nameFilters: [tr("dialog.json_filter")]; defaultSuffix: "json"; onAccepted: send({op: "export", path: localPath(selectedFile)}) }
    Sheet {
        id: importConfirm
        title: tr("dialog.import_confirm.title")
        ColumnLayout {
            width: parent.width
            spacing: 20
            Copy { text: tr("dialog.import_confirm.body"); wrapMode: Text.Wrap; Layout.fillWidth: true }
            RowLayout { Layout.alignment: Qt.AlignRight; ActionButton { text: tr("app.cancel"); onClicked: importConfirm.close() } ActionButton { text: tr("dialog.import_confirm.confirm"); primary: true; onClicked: { importConfirm.close(); send({op: "import", path: localPath(importFile.selectedFile)}) } } }
        }
    }
    Sheet {
        id: moveConfirm
        title: movePlan && movePlan.bundle ? tr("dialog.move_confirm.bundle_title") : tr("dialog.move_confirm.title")
        ColumnLayout {
            width: parent.width
            spacing: 18
            Copy { text: movePlan ? tr("dialog.move_confirm.count", {count: movePlan.entries.length}) : ""; Layout.fillWidth: true }
            ScrollView { implicitWidth: 0; contentWidth: availableWidth; Layout.fillWidth: true; Layout.preferredHeight: Math.min(260, confirmationText.implicitHeight + 20); clip: true; Memo { id: confirmationText; readOnly: true; width: parent.width; text: movePlan ? movePlan.entries.map(row => row.source + "\n→ " + row.destination + (row.copy ? tr("dialog.move_confirm.other_drive") : "")).join("\n\n") : "" } }
            RowLayout { Layout.alignment: Qt.AlignRight; ActionButton { text: tr("app.cancel"); onClicked: moveConfirm.close() } ActionButton { text: tr("queue.move"); primary: true; enabled: !busy && !!movePlan; onClicked: { moveConfirm.close(); send({op: "apply_move", id: movePlan.id}) } } }
        }
    }
    Sheet {
        id: trashConfirm
        title: tr("dialog.trash.title")
        onClosed: trashRows = []
        ColumnLayout {
            width: parent.width
            spacing: 16
            Copy { text: tr("dialog.trash.body"); wrapMode: Text.Wrap; Layout.fillWidth: true }
            Tag { visible: trashRows.length > 0; text: tr("dialog.trash.count", {count: trashRows.reduce((n, row) => n + 1 + (row.companions || []).length, 0)}); fill: window.accentWash; textColor: window.ink }
            ScrollView {
                implicitWidth: 0
                contentWidth: availableWidth
                Layout.fillWidth: true
                Layout.preferredHeight: Math.min(200, trashPreview.implicitHeight + 20)
                clip: true
                Memo {
                    id: trashPreview
                    readOnly: true
                    width: parent.width
                    text: trashRows.map(row => row.path + ((row.companions || []).length ? " (+ " + row.companions.join(", ") + ")" : "")).join("\n")
                }
            }
            RowLayout {
                Layout.alignment: Qt.AlignRight
                ActionButton { text: tr("app.cancel"); onClicked: trashConfirm.close() }
                ActionButton {
                    text: tr("dialog.trash.confirm")
                    destructive: true
                    enabled: !busy && trashRows.length > 0
                    onClicked: {
                        let ids = trashRows.map(row => row.id)
                        trashConfirm.close()
                        send({op: "trash", ids: ids})
                    }
                }
            }
        }
    }
    Shortcut { sequence: "F5"; onActivated: if (!busy && !anyDialogOpen) send({op: "scan"}) }
    Shortcut { sequence: "Ctrl+R"; onActivated: if (!busy && !anyDialogOpen) send({op: "scan"}) }
    Shortcut { sequence: "Ctrl+1"; onActivated: if (!anyDialogOpen) tabs.currentIndex = 0 }
    Shortcut { sequence: "Ctrl+2"; onActivated: if (!anyDialogOpen) tabs.currentIndex = 1 }
    Shortcut { sequence: "Ctrl+3"; onActivated: if (!anyDialogOpen) tabs.currentIndex = 2 }
    Shortcut { sequence: "Ctrl+4"; onActivated: if (!anyDialogOpen) tabs.currentIndex = 3 }
    Shortcut { sequence: "Ctrl+5"; onActivated: if (!anyDialogOpen) tabs.currentIndex = 4 }
    Shortcut { sequence: "Ctrl+F"; onActivated: { if (anyDialogOpen) return; if (tabs.currentIndex === 0 && queueFilter.visible) queueFilter.forceActiveFocus(); else if (tabs.currentIndex === 3) historyFilter.forceActiveFocus() } }
    Shortcut { sequence: "Ctrl+A"; enabled: tabs.currentIndex === 0 && !queueFilter.activeFocus && !busy && !anyDialogOpen; onActivated: selectAllReady() }
    Shortcut { sequence: "Escape"; onActivated: if (!anyDialogOpen && Object.keys(selected).length > 0) selected = ({}) }
    Shortcut { sequence: "Delete"; enabled: tabs.currentIndex === 0 && !queueFilter.activeFocus && !anyDialogOpen && trashSelected.enabled; onActivated: requestTrash(selectedRows) }
    Sheet {
        id: deleteConfirm
        title: tr("dialog.delete_confirm.title")
        onClosed: deleteRequest = null
        ColumnLayout {
            width: parent.width
            spacing: 16
            Copy { text: deleteRequest ? tr("dialog.delete_confirm.body", {name: deleteRequest.label}) : ""; wrapMode: Text.Wrap; Layout.fillWidth: true }
            RowLayout {
                Layout.alignment: Qt.AlignRight
                ActionButton { text: tr("app.cancel"); onClicked: deleteConfirm.close() }
                ActionButton {
                    text: tr("app.delete")
                    destructive: true
                    enabled: !busy && !!deleteRequest
                    onClicked: {
                        let fn = deleteRequest.run
                        deleteConfirm.close()
                        fn()
                    }
                }
            }
        }
    }
    Sheet {
        id: duplicateDialog
        title: tr("dialog.duplicates.title")
        ColumnLayout {
            width: parent.width
            spacing: 12
            Copy { text: duplicatePaths.length ? tr("dialog.duplicates.found", {count: duplicatePaths.length}) : tr("dialog.duplicates.none"); Layout.fillWidth: true }
            Repeater {
                model: duplicatePaths
                RowLayout {
                    required property string modelData
                    Layout.fillWidth: true
                    Copy { text: modelData; wrapMode: Text.Wrap; Layout.fillWidth: true }
                    ActionButton { text: tr("dialog.duplicates.open_folder"); onClicked: revealFile(modelData) }
                }
            }
            ActionButton { text: tr("app.close"); Layout.alignment: Qt.AlignRight; onClicked: duplicateDialog.close() }
        }
    }
    Sheet {
        id: undoDialog
        property int undoCount: 0
        title: undoRequest && undoRequest.op === "undo_batch" ? tr("dialog.undo.batch_title") : tr("dialog.undo.bundle_title")
        ColumnLayout {
            width: parent.width
            spacing: 16
            Tag { visible: undoDialog.undoCount > 0; text: tr("dialog.undo.count", {count: undoDialog.undoCount}); fill: window.accentWash; textColor: window.ink }
            Small { text: tr("dialog.undo.hint"); Layout.fillWidth: true }
            RowLayout {
                Layout.alignment: Qt.AlignRight
                ActionButton { text: tr("app.back"); onClicked: undoDialog.close() }
                ActionButton { text: tr("dialog.undo.confirm"); primary: true; enabled: !busy; onClicked: { undoDialog.close(); send(undoRequest) } }
            }
        }
    }
    Sheet {
        id: autoConfirm
        title: tr("dialog.auto.title")
        ColumnLayout {
            width: parent.width
            spacing: 18
            Copy { text: tr("dialog.auto.body"); wrapMode: Text.Wrap; Layout.fillWidth: true }
            Tag { text: tr("dialog.auto.count", {count: automaticCandidates.length}); fill: window.accentWash; textColor: window.ink }
            ScrollView { implicitWidth: 0; contentWidth: availableWidth; Layout.fillWidth: true; Layout.preferredHeight: Math.min(180, autoPreview.implicitHeight + 20); visible: automaticCandidates.length > 0; clip: true; Memo { id: autoPreview; readOnly: true; width: parent.width; text: automaticCandidates.map(row => row.name + " → " + destinationPath(row.source, row.destination)).join("\n") } }
            Small { text: tr("dialog.auto.hint"); Layout.fillWidth: true }
            RowLayout { Layout.alignment: Qt.AlignRight; ActionButton { text: tr("dialog.auto.keep_manual"); onClicked: autoConfirm.close() } ActionButton { text: tr("dialog.auto.confirm"); primary: true; onClicked: { autoConfirm.close(); setMode("automatic") } } }
        }
    }
    Sheet {
        id: categoryDialog
        property int categoryIndex: -1
        property string categoryId: ""
        property bool rebind: false
        title: categoryIndex < 0 ? tr("category_dialog.title_new") : tr("category_dialog.title_edit")
        onRejected: pendingDecision = null
        onClosed: rebind = false
        ColumnLayout {
            width: parent.width
            spacing: 12
            Copy { text: tr("category_dialog.name") }
            Input { id: categoryName; Layout.fillWidth: true; placeholderText: tr("category_dialog.name_placeholder"); onAccepted: if (categorySaveButton.enabled) categorySaveButton.clicked() }
            Copy { text: tr("category_dialog.folder") }
            RowLayout { Layout.fillWidth: true; Input { id: categoryFolder; Layout.fillWidth: true; Layout.minimumWidth: 180; placeholderText: tr("category_dialog.folder_placeholder"); onAccepted: if (categorySaveButton.enabled) categorySaveButton.clicked() } ActionButton { text: tr("app.choose"); onClicked: chooseFolder("category", "") } }
            Small { text: tr("category_dialog.folder_hint"); Layout.fillWidth: true }
            RowLayout {
                Layout.alignment: Qt.AlignRight
                Layout.topMargin: 10
                ActionButton { text: tr("app.cancel"); onClicked: { pendingDecision = null; categoryDialog.close() } }
                ActionButton {
                    id: categorySaveButton
                    text: tr("category_dialog.save"); primary: true; enabled: !busy && categoryName.text.trim().length > 0 && categoryFolder.text.trim().length > 0
                    onClicked: {
                        let value = copy(config), item = {id: categoryDialog.categoryId, name: categoryName.text.trim(), folder: categoryFolder.text.trim()}
                        if (categoryDialog.categoryIndex < 0) value.categories.push(item)
                        else {
                            let previous = value.categories[categoryDialog.categoryIndex]
                            if (!categoryDialog.rebind && previous.folder === item.folder) {
                                item.device = previous.device
                                item.volume = previous.volume
                            }
                            value.categories[categoryDialog.categoryIndex] = item
                        }
                        categoryDialog.close(); saveConfig(value)
                    }
                }
            }
        }
    }
    Sheet {
        id: ruleDialog
        property int ruleIndex: -1
        property string ruleId: ""
        property string selectedCategoryId: ""
        property bool tested: false
        property bool awaitingTest: false
        property string matchesText: ""
        property var scopePaths: [""]
        title: ruleIndex < 0 ? tr("rule_dialog.title_new") : tr("rule_dialog.title_edit")
        width: Math.min(window.width - 64, 700)
        ColumnLayout {
            width: parent.width
            spacing: 10
            Copy { text: tr("rule_dialog.name") }
            Input { id: ruleName; enabled: !busy; Layout.fillWidth: true; placeholderText: tr("rule_dialog.name_placeholder") }
            RowLayout {
                Layout.fillWidth: true
                spacing: 16
                ColumnLayout { Layout.fillWidth: true; Copy { text: tr("rule_dialog.extensions") } Input { id: extensions; enabled: !busy; Layout.fillWidth: true; placeholderText: "zip, tar.gz"; onTextEdited: ruleDialog.tested = false } }
                ColumnLayout { Layout.fillWidth: true; Copy { text: tr("rule_dialog.pattern") } Input { id: pattern; enabled: !busy; Layout.fillWidth: true; placeholderText: "Screenshot*"; onTextEdited: ruleDialog.tested = false } }
            }
            RowLayout {
                Layout.fillWidth: true
                spacing: 12
                Copy { text: tr("rule_dialog.domain") }
                Input { id: ruleDomain; enabled: !busy; Layout.fillWidth: true; placeholderText: tr("rule_dialog.domain_placeholder"); onTextEdited: ruleDialog.tested = false }
            }
            Small { text: tr("rule_dialog.condition_hint"); Layout.fillWidth: true }
            RowLayout {
                Layout.fillWidth: true
                spacing: 16
                ColumnLayout { Layout.fillWidth: true; Copy { text: tr("rule_dialog.category") } Select { id: ruleCategory; enabled: !busy; Layout.fillWidth: true; model: config.categories; textRole: "name"; onActivated: { ruleDialog.selectedCategoryId = config.categories[currentIndex] ? config.categories[currentIndex].id : "" } } }
                ColumnLayout { Layout.fillWidth: true; Copy { text: tr("rule_dialog.action") } Select { id: ruleAction; enabled: !busy; Layout.fillWidth: true; model: [tr("rules.action_move"), tr("rules.action_suggest")] } }
            }
            Check { id: ruleActive; text: tr("rule_dialog.active"); enabled: !busy }
            Check { id: ruleSeasons; text: tr("rule_dialog.seasons"); enabled: !busy }
            RowLayout {
                Layout.fillWidth: true
                visible: additionalSources.length > 0 || ruleScope.currentIndex > 0
                Copy { text: tr("rule_dialog.scope") }
                Select {
                    id: ruleScope
                    Layout.fillWidth: true
                    enabled: !busy
                    model: ruleDialog.scopePaths.map(path => path || tr("rule_dialog.all_folders"))
                    onActivated: ruleDialog.tested = false
                }
            }
            Small { text: tr("rule_dialog.priority_hint"); Layout.fillWidth: true }
            RowLayout { Layout.fillWidth: true; ActionButton { text: ruleDialog.awaitingTest ? tr("rule_dialog.testing") : tr("rule_dialog.test"); enabled: !busy; onClicked: { ruleDialog.awaitingTest = true; send({op: "test", condition: conditionFromEditor(), source: ruleDialog.scopePaths[ruleScope.currentIndex] || null}) } } Small { text: ruleDialog.tested ? tr("rule_dialog.tested") : tr("rule_dialog.test_required"); color: ruleDialog.tested ? window.success : window.muted; Layout.fillWidth: true } }
            ScrollView { implicitWidth: 0; contentWidth: availableWidth; Layout.fillWidth: true; Layout.preferredHeight: 92; clip: true; Memo { width: parent.width; readOnly: true; text: ruleDialog.matchesText; placeholderText: tr("rule_dialog.matches_placeholder") } }
            RowLayout {
                Layout.alignment: Qt.AlignRight
                ActionButton { text: tr("app.cancel"); onClicked: ruleDialog.close() }
                ActionButton {
                    text: tr("rule_dialog.save"); primary: true
                    enabled: ruleDialog.tested && !busy && config.categories.length > 0 && ruleName.text.trim().length > 0
                    onClicked: {
                        let value = copy(config)
                        let rule = {id: ruleDialog.ruleId, name: ruleName.text.trim(), condition: conditionFromEditor(), category_id: config.categories[ruleCategory.currentIndex].id, action: ruleAction.currentIndex === 0 ? "move" : "suggest", active: ruleActive.checked}
                        rule.source = ruleDialog.scopePaths[ruleScope.currentIndex] || null
                        rule.seasons = ruleSeasons.checked
                        if (ruleDialog.ruleIndex < 0) value.rules.unshift(rule)
                        else value.rules[ruleDialog.ruleIndex] = rule
                        ruleDialog.close(); saveConfig(value)
                    }
                }
            }
        }
    }
    Sheet {
        id: exclusionDialog
        property int exclusionIndex: -1
        title: exclusionIndex < 0 ? tr("dialog.exclusion.title") : tr("dialog.exclusion.title_edit")
        ColumnLayout {
            width: parent.width
            spacing: 12
            Small { text: tr("dialog.exclusion.hint"); Layout.fillWidth: true }
            Copy { text: tr("rule_dialog.extensions") }
            Input { id: exclusionExt; Layout.fillWidth: true; placeholderText: "bak, log"; onAccepted: if (exclusionSaveButton.enabled) exclusionSaveButton.clicked() }
            Copy { text: tr("rule_dialog.pattern") }
            Input { id: exclusionPattern; Layout.fillWidth: true; placeholderText: "keep-*"; onAccepted: if (exclusionSaveButton.enabled) exclusionSaveButton.clicked() }
            Copy { text: tr("rule_dialog.domain") }
            Input { id: exclusionDomain; Layout.fillWidth: true; placeholderText: tr("rule_dialog.domain_placeholder"); onAccepted: if (exclusionSaveButton.enabled) exclusionSaveButton.clicked() }
            RowLayout {
                Layout.alignment: Qt.AlignRight
                ActionButton { text: tr("app.cancel"); onClicked: exclusionDialog.close() }
                ActionButton {
                    id: exclusionSaveButton
                    text: exclusionDialog.exclusionIndex < 0 ? tr("dialog.exclusion.add") : tr("app.save")
                    primary: true
                    enabled: !busy && (exclusionExt.text.split(/[,;\s]+/).map(x => x.replace(/^\./, "")).filter(x => x.length).length > 0 || exclusionPattern.text.trim().length > 0 || exclusionDomain.text.trim().length > 0)
                    onClicked: {
                        let value = copy(config)
                        let item = {
                            extensions: exclusionExt.text.split(/[,;\s]+/).map(x => x.replace(/^\./, "").toLowerCase()).filter(x => x.length),
                            pattern: exclusionPattern.text,
                            domain: exclusionDomain.text.trim().toLowerCase()
                        }
                        if (exclusionDialog.exclusionIndex < 0) value.exclusions.push(item)
                        else value.exclusions[exclusionDialog.exclusionIndex] = item
                        exclusionDialog.close()
                        saveConfig(value)
                    }
                }
            }
        }
    }
    Sheet {
        id: aboutDialog
        title: tr("app.about")
        ColumnLayout {
            width: parent.width
            spacing: 16
            Copy { text: Qt.application.displayName + " · " + Qt.application.version; font.bold: true }
            Small { text: tr("app.about_body"); Layout.fillWidth: true }
            RowLayout { Layout.fillWidth: true; ActionButton { text: tr("app.source_code"); onClicked: openExternalUrl("https://github.com/skyarse/Disassembly-downloads") } Item { Layout.fillWidth: true } ActionButton { text: tr("app.close"); onClicked: aboutDialog.close() } }
        }
    }

    Item {
        id: page
        anchors.fill: parent
        Rectangle { anchors.fill: parent; color: window.canvasColor }
        RowLayout {
            anchors.fill: parent
            spacing: 0
            Rectangle {
                Layout.preferredWidth: window.width < 1000 ? 204 : 224
                Layout.fillHeight: true
                color: window.sideColor
                Rectangle { anchors.right: parent.right; height: parent.height; width: 1; color: window.lineColor }
                ColumnLayout {
                    anchors.fill: parent
                    anchors.margins: 16
                    spacing: 8
                    RowLayout {
                        Layout.fillWidth: true
                        Layout.topMargin: 12
                        Layout.bottomMargin: 28
                        spacing: 12
                        Rectangle { Layout.preferredWidth: 40; Layout.preferredHeight: 40; radius: 12; color: window.accent; LineIcon { anchors.centerIn: parent; symbol: "download"; ink: "#50320a" } }
                        Copy { text: Qt.application.displayName; font.pixelSize: 16; font.bold: true; lineHeight: 1.15; Layout.fillWidth: true }
                    }
                    Repeater {
                        model: [{title: tr("nav.queue"), icon: "queue"}, {title: tr("nav.rules"), icon: "rules"}, {title: tr("nav.categories"), icon: "folder"}, {title: tr("nav.history"), icon: "history"}, {title: tr("nav.settings"), icon: "settings"}]
                        Button {
                            id: nav
                            required property var modelData
                            required property int index
                            enabled: !appState.first_run || index === 4
                            Layout.fillWidth: true
                            implicitHeight: 46
                            leftPadding: 12
                            rightPadding: 12
                            checked: tabs.currentIndex === index
                            contentItem: RowLayout {
                                spacing: 12
                                LineIcon { symbol: nav.modelData.icon; ink: nav.checked ? (window.dark ? window.accent : "#aa6c09") : window.muted; Layout.preferredWidth: 21; Layout.preferredHeight: 21 }
                                Copy { text: nav.modelData.title; color: nav.checked ? window.ink : window.muted; font.bold: nav.checked; Layout.fillWidth: true }
                                Tag { visible: nav.index === 0 && queueRows.length > 0; text: queueRows.length; fill: nav.checked ? window.cardColor : window.canvasColor; implicitHeight: 23; implicitWidth: Math.max(24, children[0].implicitWidth + 12) }
                            }
                            background: Rectangle { radius: 9; color: nav.checked ? window.accentWash : (nav.hovered ? window.canvasColor : "transparent"); border.color: nav.activeFocus ? window.accent : "transparent" }
                            onClicked: tabs.currentIndex = index
                            Accessible.name: modelData.title
                        }
                    }
                    Item { Layout.fillHeight: true }
                    Rectangle { Layout.fillWidth: true; implicitHeight: 1; color: window.lineColor; Layout.bottomMargin: 8 }
                    Small { text: appState.first_run ? tr("sidebar.folder_unconfigured") : tr("sidebar.folder_configured"); font.pixelSize: 10; font.letterSpacing: 1; Layout.fillWidth: true }
                    Copy { text: basename(config.root); font.pixelSize: 13; elide: Text.ElideMiddle; Layout.fillWidth: true }
                    Small { text: tr("app.local_note"); font.pixelSize: 11; Layout.fillWidth: true; Layout.topMargin: 8 }
                    Button {
                        id: aboutButton
                        text: tr("app.about")
                        Layout.fillWidth: true
                        implicitHeight: 34
                        leftPadding: 8
                        rightPadding: 8
                        contentItem: Small { text: aboutButton.text; verticalAlignment: Text.AlignVCenter }
                        background: Rectangle { radius: 8; color: aboutButton.hovered ? window.canvasColor : "transparent"; border.color: aboutButton.activeFocus ? window.accent : "transparent"; border.width: aboutButton.activeFocus ? 2 : 1 }
                        onClicked: aboutDialog.open()
                    }
                }
            }
            ColumnLayout {
                Layout.fillWidth: true
                Layout.fillHeight: true
                Layout.margins: window.width < 1000 ? 22 : 30
                spacing: 22
                RowLayout {
                    Layout.fillWidth: true
                    spacing: 16
                    ColumnLayout {
                        Layout.fillWidth: true
                        Layout.minimumWidth: 0
                        spacing: 7
                        Copy { text: pageTitles[tabs.currentIndex]; font.pixelSize: 25; font.bold: true; Layout.fillWidth: true; elide: Text.ElideRight }
                        Small { text: pageHints[tabs.currentIndex]; Layout.fillWidth: true }
                    }
                    BusyIndicator { visible: busy; running: busy; Layout.preferredWidth: 25; Layout.preferredHeight: 25 }
                    Tag { text: appState.first_run ? tr("mode.setup") : mode === "automatic" ? tr("mode.automatic") : mode === "paused" ? tr("mode.paused") : tr("mode.manual"); textColor: mode === "automatic" ? window.success : window.muted; fill: window.cardColor }
                    ActionButton {
                        objectName: "modeButton"
                        text: mode === "automatic" ? tr("mode.btn.pause") : mode === "paused" ? tr("mode.btn.resume") : tr("mode.btn.enable_auto")
                        primary: mode !== "automatic"
                        enabled: !appState.first_run && (!busy || (mode === "automatic" && pendingOperation !== "set_mode"))
                        onClicked: mode === "automatic" ? setMode("paused") : requestAutomatic()
                    }
                }
                StackLayout {
                    Layout.fillWidth: true
                    Layout.fillHeight: true
                    currentIndex: tabs.currentIndex
                    ColumnLayout {
                        spacing: 16
                        Flow {
                            Layout.fillWidth: true
                            spacing: 8
                            ActionButton { text: tr("queue.refresh"); enabled: !busy; onClicked: send({op: "scan"}) }
                            ActionButton {
                                id: selectionButton
                                text: selectedRows.length ? tr("queue.clear_selection") : tr("queue.select_all")
                                enabled: !busy && readyQueueRows.length > 0
                                onClicked: {
                                    if (selectedRows.length) selected = ({})
                                    else selectAllReady()
                                }
                            }
                            ActionButton {
                                text: (appState.deferred_count || 0) > 0 ? tr("queue.show_deferred_count", {count: appState.deferred_count}) : tr("queue.show_deferred")
                                enabled: !busy && (appState.deferred_count || 0) > 0
                                onClicked: send({op: "show_deferred"})
                            }
                            ActionButton { id: trashSelected; text: tr("queue.trash_selected", {count: selectedRows.length}); destructive: true; enabled: !busy && selectedRows.length > 0; onClicked: requestTrash(selectedRows) }
                            ActionButton { text: tr("queue.move_selected", {count: selectedRows.length}); primary: true; enabled: !busy && selectedRows.length > 0; onClicked: confirmMove(selectedRows) }
                        }
                        Flow {
                            Layout.fillWidth: true
                            spacing: 8
                            ActionButton { text: tr("queue.add_bundle"); enabled: !busy && !appState.first_run; onClicked: chooseFolder("directory", "") }
                            ActionButton {
                                text: tr("queue.move_bundle")
                                enabled: !busy && selectedRows.length > 1
                                onClicked: {
                                    bundleRows = selectedRows
                                    if (bundleRows.length < 2) return
                                    if (bundleRows.some(row => row.source !== bundleRows[0].source)) { notice = tr("notice.same_source_bundle"); return }
                                    chooseFolder("bundle", "", bundleRows[0].source)
                                }
                            }
                        }
                        RowLayout {
                            Layout.fillWidth: true
                            spacing: 10
                            visible: queueRows.length > 0 || queueFilter.text.length > 0
                            Input { id: queueFilter; Layout.fillWidth: true; placeholderText: tr("queue.search"); Accessible.name: tr("queue.search") }
                            Select {
                                Layout.preferredWidth: 185
                                model: [tr("queue.sort_name"), tr("queue.sort_newest"), tr("queue.sort_size")]
                                currentIndex: ["name", "newest", "size"].indexOf(queueSort)
                                onActivated: queueSort = ["name", "newest", "size"][currentIndex]
                            }
                        }
                        Tag { visible: waitingCount > 0; text: tr("queue.auto_waiting", {count: waitingCount}); fill: window.accentWash; textColor: window.ink }
                        ListView {
                            id: queueList
                            objectName: "queueList"
                            Layout.fillWidth: true
                            Layout.fillHeight: true
                            clip: true
                            spacing: 14
                            model: visibleQueueRows
                            ScrollBar.vertical: ScrollBar {}
                            delegate: Card {
                                required property var modelData
                                width: queueList.width - (queueList.contentHeight > queueList.height ? 12 : 0)
                                padding: 18
                                RowLayout {
                                    Layout.fillWidth: true
                                    spacing: 12
                                    Check { enabled: modelData.ready && !busy; checked: !!selected[modelData.id]; onToggled: select(modelData, checked); Accessible.name: tr("queue.select_file", {name: modelData.name}) }
                                    Rectangle {
                                        Layout.preferredWidth: 42; Layout.preferredHeight: 44; radius: 9; color: window.accentWash
                                        Copy { anchors.centerIn: parent; text: fileBadge(modelData); color: window.dark ? window.accent : "#a16b19"; font.pixelSize: 10; font.bold: true }
                                    }
                                    ColumnLayout {
                                        Layout.fillWidth: true
                                        Layout.minimumWidth: 0
                                        spacing: 5
                                        Copy { text: modelData.name; font.bold: true; Layout.fillWidth: true; elide: Text.ElideMiddle }
                                        Small { text: "→ " + modelData.planned_name; visible: !!(modelData.planned_name || "").length && modelData.planned_name !== modelData.name; color: window.success; Layout.fillWidth: true; elide: Text.ElideMiddle; maximumLineCount: 1 }
                                        Small { text: modelData.reason; color: modelData.blocked ? window.danger : window.muted; Layout.fillWidth: true; wrapMode: Text.Wrap }
                                        Small { text: tr("queue.origin", {host: modelData.origin_host}); visible: !!(modelData.origin_host || "").length; Layout.fillWidth: true; elide: Text.ElideRight; maximumLineCount: 1 }
                                        Small { text: (modelData.companions || []).join(", "); visible: !!(modelData.companions || []).length; Layout.fillWidth: true; elide: Text.ElideRight; maximumLineCount: 1 }
                                        Small { text: modelData.source; visible: additionalSources.length > 0; Layout.fillWidth: true; elide: Text.ElideMiddle; maximumLineCount: 1 }
                                    }
                                    Small { text: modelData.directory ? tr("queue.folder_badge") : sizeLabel(modelData.size) }
                                }
                                RowLayout {
                                    Layout.fillWidth: true
                                    spacing: 12
                                    Select {
                                        Layout.preferredWidth: 200
                                        Layout.minimumWidth: 150
                                        model: config.categories
                                        textRole: "name"
                                        currentIndex: {
                                            let id = chosenCategory(modelData)
                                            return config.categories.findIndex(category => id ? category.id === id : category.folder === target(modelData))
                                        }
                                        displayText: currentIndex >= 0 ? config.categories[currentIndex].name : tr("queue.choose_category")
                                        enabled: !busy
                                        onActivated: setDestination(modelData.id, {categoryId: config.categories[currentIndex].id})
                                    }
                                    Small { text: target(modelData) ? destinationPath(modelData.source, target(modelData)) : tr("queue.no_destination"); Layout.fillWidth: true; elide: Text.ElideMiddle; maximumLineCount: 1 }
                                    ActionButton { text: tr("queue.other_folder"); enabled: !busy; onClicked: chooseFolder("target", modelData.id, modelData.source) }
                                }
                                Flow {
                                    Layout.fillWidth: true
                                    spacing: 8
                                    ActionButton { text: tr("queue.reveal"); onClicked: revealFile(modelData.path) }
                                    ActionButton { text: tr("queue.open_file"); visible: !modelData.directory; onClicked: openExternalPath(modelData.path) }
                                    ActionButton { text: tr("queue.create_rule"); enabled: !busy && !modelData.directory && !!target(modelData); onClicked: ruleFromDecision(modelData) }
                                    ActionButton { text: tr("queue.open_origin"); visible: !!(modelData.origin_page || modelData.origin_file); onClicked: openExternalUrl(modelData.origin_page || modelData.origin_file) }
                                    ActionButton { text: tr("queue.duplicates"); enabled: !busy && modelData.ready && !modelData.directory; onClicked: chooseFolder("duplicates", modelData.id, modelData.source) }
                                    ActionButton { text: tr("queue.trash"); destructive: true; enabled: !busy && modelData.ready; onClicked: requestTrash([modelData]) }
                                    ActionButton { text: tr("queue.defer"); enabled: !busy; onClicked: send({op: "defer", id: modelData.id}) }
                                    ActionButton { text: tr("queue.move"); primary: true; enabled: !busy && modelData.ready && !!target(modelData); onClicked: confirmMove([modelData]) }
                                }
                            }
                            ColumnLayout {
                                anchors.centerIn: parent
                                width: Math.min(parent.width - 48, 460)
                                spacing: 14
                                visible: queueList.count === 0
                                Rectangle { Layout.alignment: Qt.AlignHCenter; width: 72; height: 72; radius: 22; color: window.accentWash; LineIcon { anchors.centerIn: parent; width: 32; height: 32; symbol: "queue"; ink: window.dark ? window.accent : "#b47b1e" } }
                                Heading { text: queueRows.length > 0 ? tr("queue.no_matches_title") : (mode === "automatic" ? tr("queue.empty.auto_title") : tr("queue.empty.manual_title")); Layout.fillWidth: true; horizontalAlignment: Text.AlignHCenter }
                                Small { text: queueRows.length > 0 ? tr("queue.no_matches_hint") : (mode === "automatic" ? tr("queue.empty.auto_hint") : tr("queue.empty.manual_hint")); Layout.fillWidth: true; horizontalAlignment: Text.AlignHCenter }
                            }
                        }
                    }
                    ColumnLayout {
                        spacing: 16
                        RowLayout { Layout.fillWidth: true; Small { text: tr("rules.hint"); Layout.fillWidth: true } ActionButton { text: tr("rules.new"); primary: true; enabled: !busy && config.categories.length > 0; onClicked: editRule(-1, null) } }
                        ListView {
                            id: rulesList
                            Layout.fillWidth: true
                            Layout.fillHeight: true
                            spacing: 12
                            clip: true
                            model: config.rules
                            ScrollBar.vertical: ScrollBar {}
                            delegate: Card {
                                required property var modelData
                                required property int index
                                width: rulesList.width - (rulesList.contentHeight > rulesList.height ? 12 : 0)
                                padding: 18
                                RowLayout {
                                    Layout.fillWidth: true
                                    spacing: 12
                                    Check { checked: modelData.active; enabled: !busy; onToggled: { let value = copy(config); value.rules[index].active = checked; saveConfig(value) } Accessible.name: tr("rules.activate", {name: modelData.name}) }
                                    ColumnLayout {
                                        Layout.fillWidth: true
                                        Layout.minimumWidth: 0
                                        spacing: 5
                                        Copy { text: (index + 1) + ". " + modelData.name; font.bold: true; Layout.fillWidth: true; elide: Text.ElideRight }
                                        Small { text: (modelData.condition.pattern || tr("rules.any_name")) + " · " + (modelData.condition.extensions.length ? modelData.condition.extensions.map(ext => "." + ext).join(", ") : tr("rules.any_ext")) + (modelData.condition.domain ? " · " + modelData.condition.domain : ""); Layout.fillWidth: true; elide: Text.ElideRight; maximumLineCount: 1 }
                                        Small {
                                            readonly property bool missingSource: !!modelData.source && !sourcePaths.includes(modelData.source)
                                            text: missingSource ? tr("rules.missing_source", {path: modelData.source}) : (modelData.source || "")
                                            color: missingSource ? window.danger : window.muted
                                            visible: !!modelData.source
                                            Layout.fillWidth: true
                                            elide: Text.ElideMiddle
                                            maximumLineCount: 1
                                        }
                                    }
                                    Tag { text: modelData.action === "move" ? tr("rules.action_move") : tr("rules.action_suggest"); fill: modelData.action === "move" ? window.accentWash : window.sideColor; textColor: window.ink }
                                }
                                RowLayout {
                                    Layout.fillWidth: true
                                    spacing: 8
                                    Small { text: "→ " + ((config.categories.find(category => category.id === modelData.category_id) || {}).folder || tr("rules.category_missing")); Layout.fillWidth: true; elide: Text.ElideMiddle; maximumLineCount: 1 }
                                    ActionButton { text: "↑"; compact: true; enabled: !busy && index > 0; Accessible.name: tr("rules.move_up"); onClicked: { let value = copy(config), rule = value.rules.splice(index, 1)[0]; value.rules.splice(index - 1, 0, rule); saveConfig(value) } }
                                    ActionButton { text: "↓"; compact: true; enabled: !busy && index + 1 < config.rules.length; Accessible.name: tr("rules.move_down"); onClicked: { let value = copy(config), rule = value.rules.splice(index, 1)[0]; value.rules.splice(index + 1, 0, rule); saveConfig(value) } }
                                    ActionButton { text: tr("app.edit"); enabled: !busy; onClicked: editRule(index, modelData) }
                                    ActionButton { text: tr("app.delete"); destructive: true; enabled: !busy; onClicked: confirmDelete(modelData.name, function() { let value = copy(config); value.rules.splice(index, 1); saveConfig(value) }) }
                                }
                            }
                            Small { anchors.centerIn: parent; width: parent.width - 48; horizontalAlignment: Text.AlignHCenter; visible: rulesList.count === 0; text: tr("rules.empty") }
                        }
                    }
                    ColumnLayout {
                        spacing: 16
                        RowLayout { Layout.fillWidth: true; Small { text: tr("categories.hint"); Layout.fillWidth: true } ActionButton { text: tr("categories.new"); primary: true; enabled: !busy; onClicked: { categoryDialog.categoryIndex = -1; categoryDialog.categoryId = "category-" + Date.now(); categoryName.text = ""; categoryFolder.text = ""; categoryDialog.open() } } }
                        ListView {
                            id: categoriesList
                            Layout.fillWidth: true
                            Layout.fillHeight: true
                            spacing: 12
                            clip: true
                            model: config.categories
                            ScrollBar.vertical: ScrollBar {}
                            delegate: Card {
                                required property var modelData
                                required property int index
                                width: categoriesList.width - (categoriesList.contentHeight > categoriesList.height ? 12 : 0)
                                padding: 18
                                RowLayout {
                                    Layout.fillWidth: true
                                    spacing: 14
                                    Rectangle { Layout.preferredWidth: 44; Layout.preferredHeight: 44; radius: 11; color: window.accentWash; LineIcon { anchors.centerIn: parent; symbol: "folder"; ink: window.dark ? window.accent : "#aa7215" } }
                                    ColumnLayout { Layout.fillWidth: true; Layout.minimumWidth: 0; spacing: 5; Heading { text: modelData.name; Layout.fillWidth: true; elide: Text.ElideRight } Small { text: modelData.folder; Layout.fillWidth: true; elide: Text.ElideMiddle; maximumLineCount: 1 } }
                                    ActionButton { text: tr("app.edit"); enabled: !busy; onClicked: { categoryDialog.categoryIndex = index; categoryDialog.categoryId = modelData.id; categoryName.text = modelData.name; categoryFolder.text = modelData.folder; categoryDialog.open() } }
                                    ActionButton { text: tr("app.delete"); destructive: true; enabled: !busy && !config.rules.some(rule => rule.category_id === modelData.id); onClicked: confirmDelete(modelData.name, function() { let value = copy(config); value.categories.splice(index, 1); saveConfig(value) }) }
                                }
                            }
                        }
                        Small { text: tr("categories.in_use_hint"); Layout.fillWidth: true }
                    }
                    ColumnLayout {
                        spacing: 16
                        Input { id: historyFilter; Layout.fillWidth: true; placeholderText: tr("history.search"); Accessible.name: tr("history.search_a11y") }
                        Small { text: tr("history.hint"); Layout.fillWidth: true }
                        ListView {
                            id: historyList
                            Layout.fillWidth: true
                            Layout.fillHeight: true
                            spacing: 12
                            clip: true
                            model: historyRows
                            ScrollBar.vertical: ScrollBar {}
                            delegate: Card {
                                required property var modelData
                                required property int index
                                width: historyList.width - (historyList.contentHeight > historyList.height ? 12 : 0)
                                padding: 18
                                RowLayout {
                                    Layout.fillWidth: true
                                    spacing: 14
                                    ColumnLayout {
                                        Layout.fillWidth: true
                                        Layout.minimumWidth: 0
                                        spacing: 7
                                        RowLayout { Layout.fillWidth: true; Copy { text: basename(modelData.source); font.bold: true; Layout.fillWidth: true; elide: Text.ElideMiddle } Tag { text: stateName(modelData.state); textColor: modelData.state === "moved" ? window.success : modelData.state === "needs_review" || modelData.state === "error" ? window.danger : window.muted } }
                                        Small { text: modelData.source; Layout.fillWidth: true; elide: Text.ElideMiddle; maximumLineCount: 1 }
                                        Small { text: "→ " + modelData.destination; Layout.fillWidth: true; elide: Text.ElideMiddle; maximumLineCount: 1 }
                                        Small { text: formatTimestamp(modelData.created); Layout.fillWidth: true }
                                        Small { text: modelData.message; visible: !!modelData.message; color: modelData.state === "error" || modelData.state === "needs_review" ? window.danger : window.muted; Layout.fillWidth: true }
                                    }
                                    RowLayout {
                                        spacing: 8
                                        ActionButton {
                                            text: tr("queue.reveal")
                                            visible: modelData.state === "moved" || modelData.state === "undone"
                                            onClicked: revealFile(modelData.state === "moved" ? modelData.destination : modelData.source)
                                        }
                                        ActionButton {
                                            text: modelData.group_size > 1 ? tr("history.undo_bundle") : tr("history.undo")
                                            enabled: !busy && modelData.state === "moved"
                                            onClicked: {
                                                let command = {op: "undo", id: modelData.id}
                                                if (modelData.group_size > 1) { undoRequest = command; undoDialog.undoCount = modelData.group_size; undoDialog.open() }
                                                else send(command)
                                            }
                                        }
                                    }
                                }
                                RowLayout {
                                    Layout.fillWidth: true
                                    visible: !!modelData.batch && historyRows.findIndex(entry => entry.batch === modelData.batch && entry.state === "moved") === index
                                    Small { text: tr("history.batch", {id: modelData.batch}); Layout.fillWidth: true }
                                    ActionButton { text: tr("history.undo_batch"); enabled: !busy && modelData.batch_count > 0; onClicked: { undoRequest = {op: "undo_batch", id: modelData.batch}; undoDialog.undoCount = modelData.batch_count; undoDialog.open() } }
                                }
                            }
                            ColumnLayout {
                                anchors.centerIn: parent
                                width: Math.min(parent.width - 48, 420)
                                spacing: 12
                                visible: historyList.count === 0
                                LineIcon { Layout.alignment: Qt.AlignHCenter; width: 38; height: 38; symbol: "history" }
                                Heading { text: historyData.length > 0 ? tr("history.no_matches_title") : tr("history.empty_title"); horizontalAlignment: Text.AlignHCenter; Layout.fillWidth: true; wrapMode: Text.Wrap }
                                Small { text: historyData.length > 0 ? tr("history.no_matches_hint") : tr("history.empty_hint"); horizontalAlignment: Text.AlignHCenter; Layout.fillWidth: true }
                            }
                        }
                    }
                    ScrollView {
                        id: settingsScroll
                        Layout.fillWidth: true
                        Layout.fillHeight: true
                        clip: true
                        contentWidth: availableWidth
                        ColumnLayout {
                            width: settingsScroll.availableWidth
                            spacing: 16
                            Card {
                                Layout.fillWidth: true
                                Heading { text: tr("settings.folder_title") }
                                Small { text: appState.first_run ? tr("settings.folder_first_run") : tr("settings.folder_hint"); Layout.fillWidth: true }
                                RowLayout {
                                    Layout.fillWidth: true
                                    spacing: 10
                                    Input { id: rootField; objectName: "rootField"; enabled: !busy; Layout.fillWidth: true; Layout.minimumWidth: 160; placeholderText: tr("settings.folder_placeholder"); onTextEdited: rootDirty = true; onAccepted: if (saveRootButton.enabled) saveRootButton.clicked(); Accessible.name: tr("settings.folder_title") }
                                    ActionButton { id: chooseRootButton; objectName: "chooseRootButton"; text: tr("app.choose"); enabled: !busy; onClicked: chooseFolder("root", "") }
                                    ActionButton { id: saveRootButton; objectName: "saveRootButton"; text: tr("app.save"); primary: true; enabled: !busy && rootField.text.trim().length > 0; onClicked: { let value = copy(config); value.root = rootField.text.trim(); saveConfig(value, true) } }
                                }
                                Small { visible: rootDirty; text: tr("settings.unsaved_folder"); color: window.accent; Layout.fillWidth: true }
                                RowLayout {
                                    Layout.fillWidth: true
                                    Check { text: tr("settings.auto_sort"); enabled: !busy && !appState.first_run && !rootDirty; checked: config.root_automatic; onToggled: updateSource(-1, "root_automatic", checked) }
                                    Check { text: tr("settings.only_new_long"); enabled: !busy && !appState.first_run && !rootDirty; checked: !!config.only_new; onToggled: updateSource(-1, "only_new", checked) }
                                }
                                Small { text: tr("settings.external_hint"); Layout.fillWidth: true }
                            }
                            Card {
                                Layout.fillWidth: true
                                visible: !appState.first_run
                                RowLayout {
                                    Layout.fillWidth: true
                                    Heading { text: tr("settings.extra_folders"); Layout.fillWidth: true }
                                    ActionButton { text: tr("settings.add_folder"); enabled: !busy; onClicked: chooseFolder("source", "") }
                                }
                                Small { text: tr("settings.extra_hint"); Layout.fillWidth: true }
                                Repeater {
                                    model: additionalSources
                                    ColumnLayout {
                                        required property var modelData
                                        required property int index
                                        Layout.fillWidth: true
                                        spacing: 5
                                        Rectangle { implicitHeight: 1; Layout.fillWidth: true; color: window.lineColor }
                                        Copy { text: modelData.path; font.bold: true; Layout.fillWidth: true; elide: Text.ElideMiddle }
                                        RowLayout {
                                            Layout.fillWidth: true
                                            Check { text: tr("settings.auto_sort"); enabled: !busy; checked: modelData.automatic; onToggled: updateSource(index, "automatic", checked) }
                                            Check { text: tr("settings.only_new"); enabled: !busy; checked: modelData.only_new; onToggled: updateSource(index, "only_new", checked) }
                                            Item { Layout.fillWidth: true }
                                            ActionButton {
                                                text: tr("app.remove")
                                                enabled: !busy
                                                onClicked: confirmDelete(modelData.path, function() {
                                                    let value = copy(config)
                                                    value.sources.splice(index, 1)
                                                    saveConfig(value)
                                                })
                                            }
                                        }
                                    }
                                }
                            }
                            Card {
                                Layout.fillWidth: true
                                Heading { text: tr("settings.mode_title") }
                                RowLayout {
                                    Layout.fillWidth: true
                                    spacing: 10
                                    ActionButton { text: tr("mode.manual"); primary: mode === "manual"; enabled: !busy && !appState.first_run; onClicked: setMode("manual") }
                                    ActionButton { text: tr("mode.automatic"); primary: mode === "automatic"; enabled: !busy && !appState.first_run; onClicked: requestAutomatic() }
                                    ActionButton { text: tr("mode.paused"); primary: mode === "paused"; enabled: !appState.first_run && mode !== "manual" && pendingOperation !== "set_mode"; onClicked: setMode("paused") }
                                }
                                Small { text: tr("settings.mode_hint_1"); Layout.fillWidth: true }
                                Small { text: tr("settings.mode_hint_2"); Layout.fillWidth: true }
                                Check { text: tr("settings.autostart"); enabled: !busy && !appState.first_run; checked: !!config.autostart; onToggled: send({op: "set_autostart", enabled: checked}) }
                                Small { text: window.trayAvailable ? tr("settings.tray_available") : tr("settings.tray_unavailable"); Layout.fillWidth: true }
                            }
                            Card {
                                Layout.fillWidth: true
                                Heading { text: tr("settings.origins_title") }
                                Check {
                                    text: tr("settings.origins_toggle")
                                    enabled: !busy
                                    checked: !!appState.download_origins
                                    onToggled: send({op: "set_download_origins", enabled: checked})
                                }
                                Small { text: tr("settings.origins_hint"); Layout.fillWidth: true }
                                Check {
                                    text: tr("settings.origins_rename_numeric")
                                    enabled: !busy && !appState.first_run
                                    checked: config.rename_numeric_from_page !== false
                                    onToggled: {
                                        let value = copy(config)
                                        value.rename_numeric_from_page = checked
                                        saveConfig(value)
                                    }
                                }
                                Small { text: tr("settings.origins_rename_hint"); Layout.fillWidth: true }
                                Small {
                                    visible: !!appState.download_origins && !!appState.bridge_health
                                    text: {
                                        let h = appState.bridge_health || ({})
                                        let list = (h.browsers || []).join(", ")
                                        return tr("settings.origins_health", {browsers: list || "—", count: h.recorded || 0})
                                    }
                                    color: window.success
                                    Layout.fillWidth: true
                                }
                                Flow {
                                    Layout.fillWidth: true
                                    spacing: 10
                                    ActionButton {
                                        text: tr("settings.origins_repair")
                                        enabled: !busy && !!appState.download_origins
                                        onClicked: send({op: "set_download_origins", enabled: true})
                                    }
                                    ActionButton {
                                        text: tr("settings.origins_folder")
                                        enabled: !!appState.download_origins && !!appState.browser_extensions
                                        onClicked: openExternalPath(appState.browser_extensions)
                                    }
                                }
                            }
                            Card {
                                Layout.fillWidth: true
                                RowLayout {
                                    Layout.fillWidth: true
                                    spacing: 18
                                    ColumnLayout { Layout.fillWidth: true; spacing: 6; Heading { text: tr("settings.appearance_title") } Small { text: tr("settings.appearance_hint"); Layout.fillWidth: true } }
                                    Select { objectName: "themeSelect"; Layout.preferredWidth: 190; enabled: !busy; model: [tr("settings.theme_system"), tr("settings.theme_light"), tr("settings.theme_dark")]; currentIndex: ["system", "light", "dark"].indexOf(themeChoice); onActivated: setTheme(["system", "light", "dark"][currentIndex]) }
                                }
                            }
                            Card {
                                Layout.fillWidth: true
                                RowLayout {
                                    Layout.fillWidth: true
                                    spacing: 18
                                    ColumnLayout { Layout.fillWidth: true; spacing: 6; Heading { text: tr("settings.language_title") } Small { text: tr("settings.language_hint"); Layout.fillWidth: true } }
                                    Select { objectName: "languageSelect"; Layout.preferredWidth: 190; enabled: !busy; model: [tr("settings.language_system"), "English", "Русский"]; currentIndex: ["system", "en", "ru"].indexOf(languageChoice); onActivated: setLanguage(["system", "en", "ru"][currentIndex]) }
                                }
                            }
                            Card {
                                Layout.fillWidth: true
                                enabled: !appState.first_run
                                RowLayout { Layout.fillWidth: true; ColumnLayout { Layout.fillWidth: true; spacing: 6; Heading { text: tr("settings.exclusions_title") } Small { text: tr("settings.exclusions_hint"); Layout.fillWidth: true } } ActionButton { text: tr("settings.exclusions_add"); enabled: !busy; onClicked: { exclusionDialog.exclusionIndex = -1; exclusionExt.text = ""; exclusionPattern.text = ""; exclusionDomain.text = ""; exclusionDialog.open() } } }
                                Repeater {
                                    model: config.exclusions
                                    RowLayout {
                                        required property var modelData
                                        required property int index
                                        Layout.fillWidth: true
                                        Small { text: (modelData.pattern || tr("rules.any_name")) + " · " + (modelData.extensions.join(", ") || tr("settings.exclusions_any_ext")) + (modelData.domain ? " · " + modelData.domain : ""); Layout.fillWidth: true; elide: Text.ElideRight; maximumLineCount: 1 }
                                        ActionButton { text: tr("app.edit"); enabled: !busy; onClicked: { exclusionDialog.exclusionIndex = index; exclusionExt.text = (modelData.extensions || []).join(", "); exclusionPattern.text = modelData.pattern || ""; exclusionDomain.text = modelData.domain || ""; exclusionDialog.open() } }
                                        ActionButton { text: tr("app.delete"); destructive: true; enabled: !busy; onClicked: confirmDelete(modelData.pattern || modelData.extensions.join(", ") || modelData.domain, function() { let value = copy(config); value.exclusions.splice(index, 1); saveConfig(value) }) }
                                    }
                                }
                                Small { text: config.exclusions.length === 0 ? tr("settings.exclusions_empty") : tr("settings.exclusions_temp_hint"); Layout.fillWidth: true }
                            }
                            Card {
                                Layout.fillWidth: true
                                Heading { text: tr("settings.transfer_title") }
                                Small { text: tr("settings.transfer_hint"); Layout.fillWidth: true }
                                RowLayout { Layout.fillWidth: true; spacing: 10; ActionButton { text: tr("settings.import"); enabled: !busy; onClicked: importFile.open() } ActionButton { text: tr("settings.export"); enabled: !busy; onClicked: exportFile.open() } Item { Layout.fillWidth: true } }
                            }
                            Item { implicitHeight: 2; Layout.fillWidth: true }
                        }
                    }
                }
                Rectangle {
                    Layout.fillWidth: true
                    implicitHeight: statusRow.implicitHeight + 22
                    radius: 9
                    color: hasError ? (window.dark ? "#3f2520" : "#fff0ea") : window.cardColor
                    border.color: hasError ? window.danger : window.lineColor
                    RowLayout {
                        id: statusRow
                        anchors.left: parent.left
                        anchors.right: parent.right
                        anchors.verticalCenter: parent.verticalCenter
                        anchors.margins: 14
                        spacing: 10
                        Rectangle { width: 6; height: 6; radius: 3; color: hasError ? window.danger : window.success }
                        Small { text: notice; color: hasError ? window.danger : window.muted; Layout.fillWidth: true; maximumLineCount: 3; elide: Text.ElideRight }
                        ActionButton { visible: hasError; text: "×"; compact: true; Accessible.name: tr("app.close"); onClicked: dismissError() }
                    }
                }
            }
        }
    }

    function checkRootGeometry() {
        let input = rootField.mapToItem(page, 0, 0)
        let choose = chooseRootButton.mapToItem(page, 0, 0)
        let save = saveRootButton.mapToItem(page, 0, 0)
        return input.x >= 0 && input.x + rootField.width + 8 <= choose.x && choose.x + chooseRootButton.width + 8 <= save.x && save.x + saveRootButton.width <= page.width - 18 && Math.abs(choose.y - save.y) < 1 && Math.abs(chooseRootButton.height - saveRootButton.height) < 1
    }
    Timer {
        property int step: 0
        property int previousReplies: 0
        interval: 450
        repeat: true
        running: Qt.application.arguments.includes("--smoke-test") && !Qt.application.arguments.includes("--automation-test")
        onTriggered: {
            if (busy) return
            let first = Qt.application.arguments.includes("--first-run-test")
            let longCategories = Qt.application.arguments.includes("--test-long-categories")
            let expectedCategories = longCategories ? 14 : 8
            if (step === 0) {
                previousReplies = receivedReplies
                backend.request(JSON.stringify({op: "init"}))
                backend.request(JSON.stringify({op: "init"}))
            } else if (step === 1) {
                if (receivedReplies < previousReplies + 2) return
                console.log("BRIDGE_REPEAT_READY")
                tabs.currentIndex = 4
                if (!first) {
                    // A category save must update an existing choice without losing a folder draft.
                    rootField.text = config.root + "/Draft"
                    rootDirty = true
                    setDestination(queueRows[0].id, {categoryId: config.categories[1].id})
                    setDestination(queueRows[1].id, {path: config.root + "/Explicit"})
                    let edited = copy(config)
                    edited.categories[1].folder = "Renamed"
                    saveConfig(edited)
                }
            } else if (step === 2) {
                if (!first) {
                    if (!rootDirty || rootField.text !== config.root + "/Draft" || target(queueRows[0]) !== "Renamed" || target(queueRows[1]) !== config.root + "/Explicit") {
                        console.error("UI_SMOKE_FAILED draft_or_category"); Qt.quit(); return
                    }
                    if (isAutomaticCandidate({automatic: true, action: "move", blocked: true})) {
                        console.error("UI_SMOKE_FAILED blocked_file"); Qt.quit(); return
                    }
                    destinations = ({})
                    rootField.text = config.root
                    rootDirty = false
                }
                if (!checkRootGeometry() || !chooseRootButton.enabled || !saveRootButton.enabled) { console.error("UI_SMOKE_FAILED root_controls"); Qt.quit(); return }
                console.log("UI_LAYOUT_READY width=" + window.width)
                if (!first) { editRule(0, config.rules[0]); ruleCategory.popup.open() }
            } else if (step === 3) {
                if (!first && (ruleDialog.y < 0 || ruleDialog.y + ruleDialog.height > window.height)) { console.error("UI_SMOKE_FAILED rule_dialog_bounds"); Qt.quit(); return }
                if (!first) {
                    let list = ruleCategory.popup.contentItem
                    let bar = list.ScrollBar.vertical
                    if (ruleCategory.count !== expectedCategories || bar.visible !== longCategories) {
                        console.error("UI_SMOKE_FAILED category_scrollbar count=" + ruleCategory.count + " expected=" + expectedCategories + " barVisible=" + bar.visible + " contentH=" + list.contentHeight + " listH=" + list.height + " popupH=" + ruleCategory.popup.height)
                        Qt.quit(); return
                    }
                    if (longCategories) bar.position = 1 - bar.size
                    list.forceLayout()
                    let last = list.itemAtIndex(ruleCategory.count - 1)
                    let lastBottom = last ? last.mapToItem(null, 0, last.height).y : 0
                    if (!last || last.text !== "Конфиги" || last.y + last.height > list.contentY + list.height + 1 || lastBottom > window.height) {
                        console.error("UI_SMOKE_FAILED last_category"); Qt.quit(); return
                    }
                }
                ruleCategory.popup.close(); ruleDialog.close()
                chooseFolder("root", "")
            } else if (step === 4) {
                folders.close(); importFile.open()
            } else if (step === 5) {
                importFile.close()
                console.log("UI_DIALOGS_READY")
                if (window.trayAvailable) {
                    window.close()
                    if (window.visible) { console.error("UI_SMOKE_FAILED close_to_tray"); Qt.quit(); return }
                    showQueue()
                    console.log("UI_TRAY_READY")
                }
                let args = Qt.application.arguments, theme = args.indexOf("--test-theme")
                if (theme >= 0) themeChoice = args[theme + 1]
                tabs.currentIndex = first ? 4 : 0
            } else if (step === 6) {
                if (busy || appState.error || (!first && (queueList.count !== 2 || rulesList.count !== 1 || categoriesList.count !== expectedCategories))) { console.error("UI_SMOKE_FAILED " + JSON.stringify(appState)); Qt.quit(); return }
                let args = Qt.application.arguments, screenshot = args.indexOf("--screenshot")
                if (screenshot >= 0) page.grabToImage(function(result) { if (!result.saveToFile(args[screenshot + 1])) console.error("SCREENSHOT_FAILED"); console.log("QML_READY queue=" + queueList.count); Qt.quit() })
                else { console.log("QML_READY queue=" + queueList.count); Qt.quit() }
                stop()
            }
            step += 1
        }
    }
    Timer {
        property double started: 0
        property double lastTest: 0
        property bool baselineRequested: false
        property bool stopping: false
        property int afterAuto: 0
        interval: 400
        repeat: true
        running: Qt.application.arguments.includes("--automation-test")
        onTriggered: {
            if (busy) return
            if (hasError) { console.error("UI_SMOKE_FAILED automation " + notice); Qt.quit(); return }
            if (started === 0) {
                if (appState.first_run) return
                if (!baselineRequested) {
                    baselineRequested = true
                    updateSource(-1, "only_new", true)
                    return
                }
                if (!config.only_new || additionalSources.length !== 2 || !queueRows.some(row => row.name === "existing.png" && row.manual_only)) {
                    console.error("UI_SMOKE_FAILED baseline"); Qt.quit(); return
                }
                tabs.currentIndex = 1
                started = Date.now()
                requestAutomatic()
                let candidates = automaticCandidates.map(row => row.name).sort().join(",")
                if (candidates !== "Scoped.png,Show.S02E03.mkv" || !autoConfirm.visible) {
                    console.error("UI_SMOKE_FAILED auto_preview_sources"); Qt.quit(); return
                }
                autoConfirm.close()
                setMode("automatic")
                console.log("BASELINE_READY")
                return
            }
            if (stopping) {
                if (mode !== "paused") { console.error("UI_SMOKE_FAILED pause_after_automation"); Qt.quit(); return }
                if (afterAuto === 0) {
                    if (readyQueueRows.length < 2) { console.error("UI_SMOKE_FAILED selection_fixture"); Qt.quit(); return }
                    select(readyQueueRows[0], true)
                    selectionButton.clicked()
                    if (selectedRows.length) { console.error("UI_SMOKE_FAILED clear_partial_selection"); Qt.quit(); return }
                    selectionButton.clicked()
                    if (selectedRows.length !== readyQueueRows.length) { console.error("UI_SMOKE_FAILED select_all"); Qt.quit(); return }
                    queueFilter.text = "existing.png"
                    if (selectedRows.length !== 1 || selectedRows[0].name !== "existing.png") { console.error("UI_SMOKE_FAILED filter_selection"); Qt.quit(); return }
                    queueFilter.text = "no-results"
                    queueFilter.text = ""
                    if (selectedRows.length || trashSelected.enabled) { console.error("UI_SMOKE_FAILED hidden_selection"); Qt.quit(); return }
                    confirmMove(queueRows.filter(row => row.name === "existing.png"))
                } else if (afterAuto === 1) {
                    if (!moveConfirm.visible || !movePlan || !movePlan.entries[0].destination.endsWith("existing (2).png")) {
                        console.error("UI_SMOKE_FAILED exact_preview"); Qt.quit(); return
                    }
                    moveConfirm.close()
                    send({op: "apply_move", id: movePlan.id})
                } else if (afterAuto === 2) {
                    let manualMove = appState.history.find(entry => basename(entry.source) === "existing.png" && entry.state === "moved")
                    if (!manualMove || !manualMove.batch || manualMove.batch_count !== 1) { console.error("UI_SMOKE_FAILED manual_move"); Qt.quit(); return }
                    send({op: "undo_batch", id: manualMove.batch})
                } else {
                    if (!appState.history.some(entry => basename(entry.source) === "existing.png" && entry.state === "undone")) {
                        console.error("UI_SMOKE_FAILED batch_undo"); Qt.quit(); return
                    }
                    console.log("AUTOMATION_READY elapsed=" + Math.round((Date.now() - started) / 1000))
                    Qt.quit()
                    stop()
                }
                afterAuto += 1
                return
            }
            let moved = (appState.history || []).filter(entry => entry.state === "moved").map(entry => basename(entry.source))
            if (moved.includes("Screenshot.png") && moved.includes("Scoped.png") && moved.includes("Show.S02E03.ru.ass")) {
                if (!queueRows.some(row => row.name === "Manual.png") || !queueRows.some(row => row.name === "existing.png")) {
                    console.error("UI_SMOKE_FAILED manual_queue_sources"); Qt.quit(); return
                }
                if (Date.now() - started < 59000 || tabs.currentIndex !== 1) { console.error("UI_SMOKE_FAILED automation_timing"); Qt.quit(); return }
                stopping = true
                setMode("paused")
                return
            }
            if (Date.now() - started > 90000) { console.error("UI_SMOKE_FAILED automation_timeout"); Qt.quit(); stop(); return }
            if (Date.now() - lastTest > 5000) {
                lastTest = Date.now()
                send({op: "test", condition: {extensions: ["png"], pattern: ""}})
            }
        }
    }

}
