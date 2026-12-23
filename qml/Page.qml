import QtQuick
import qs.island
import "Ago.js" as Ago

// The control center page: the unread notifications, each to open or mark
// as read, then each repository's last CI state. The control center
// scrolls it when it's taller than the panel.
Item {
    id: root

    property var payload: null
    readonly property var problem: payload?.problem ?? null
    readonly property var unread: payload?.unread ?? []
    readonly property var repos: payload?.repos ?? []
    readonly property bool ready: payload?.ready ?? false
    // For the "5 min ago" of the rows.
    property real now: Date.now()

    onPayloadChanged: now = Date.now()

    function open(id: string) {
        Daemon.command("control-center", "close", []);
        Daemon.command("github", "open", [id]);
    }

    implicitHeight: column.implicitHeight

    Timer {
        interval: 60000
        repeat: true
        running: root.visible
        onTriggered: root.now = Date.now()
    }

    Column {
        id: column

        width: parent.width
        spacing: Theme.spaceSmall

        PanelHeader {
            width: parent.width
            title: !root.ready ? "GitHub" : root.unread.length === 0 ? "Nothing unread" : `${root.payload.count}${root.payload.more ? "+" : ""} unread`

            Button {
                text: "Refresh"
                icon: "refresh"
                onClicked: Daemon.command("github", "refresh", [])
            }
        }

        Problem {
            visible: root.problem !== null
            width: parent.width
            problem: root.problem
        }

        Repeater {
            model: root.unread

            ListRow {
                id: note

                required property var modelData

                width: column.width
                icon: modelData.icon
                title: modelData.title
                subtitle: `${modelData.repo} · ${modelData.label} · ${Ago.ago(modelData.at, root.now)}`
                onClicked: root.open(modelData.id)

                trailing: [
                    Button {
                        anchors.verticalCenter: parent.verticalCenter
                        text: "Open"
                        onClicked: root.open(note.modelData.id)
                    },
                    Button {
                        anchors.verticalCenter: parent.verticalCenter
                        enabled: !note.modelData.marking
                        text: "Mark as read"
                        onClicked: Daemon.command("github", "read", [note.modelData.id])
                    }
                ]
            }
        }

        SectionLabel {
            visible: root.repos.length > 0
            topPadding: Theme.spaceSmall
            text: "Last CI runs"
        }

        Repeater {
            model: root.repos

            ListRow {
                id: repo

                required property var modelData
                readonly property var words: ({
                        "failed": "Failed",
                        "running": "Running",
                        "passed": "Passed",
                        "none": "Cancelled or skipped"
                    })

                width: column.width
                title: modelData.repo
                subtitle: `${words[modelData.state] ?? ""} · ${modelData.workflow} on ${modelData.branch} · ${Ago.ago(modelData.at, root.now)}`
                onClicked: root.open(modelData.id)

                leading: Symbol {
                    anchors.centerIn: parent
                    name: ({
                            "failed": "error",
                            "running": "pending",
                            "passed": "check_circle"
                        })[repo.modelData.state] ?? "cancel"
                    size: Theme.textHeadline
                    color: repo.modelData.state === "failed" ? Theme.danger : repo.modelData.state === "passed" ? Theme.success : Theme.muted
                }

                trailing: Button {
                    anchors.verticalCenter: parent.verticalCenter
                    text: "Open"
                    onClicked: root.open(repo.modelData.id)
                }
            }
        }

        Text {
            visible: root.ready && root.problem === null && root.repos.length === 0
            width: parent.width
            text: "No workflow runs in your recent repositories"
            textFormat: Text.PlainText
            wrapMode: Text.Wrap
            color: Theme.muted
            font.pixelSize: Theme.textCaption
            font.family: Theme.fontFamily
        }
    }
}
