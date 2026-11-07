// A sample Quickshell config, which the test VM runs at startup. Edit it here, then press
// Ctrl+Alt+Backspace in the VM to restart custco and Quickshell with it.

import QtQuick
import QtQuick.Layouts
import Quickshell
import Quickshell.Io

ShellRoot {
    // A bar along the top of every screen. It reserves its space, so windows open below it.
    Variants {
        model: Quickshell.screens

        PanelWindow {
            required property var modelData

            screen: modelData
            anchors {
                top: true
                left: true
                right: true
            }
            implicitHeight: 32
            color: "#1e2430"

            RowLayout {
                anchors.fill: parent
                anchors.leftMargin: 12
                anchors.rightMargin: 12
                spacing: 12

                Text {
                    text: "custco"
                    color: "#9fb4d8"
                    font.bold: true
                    font.pixelSize: 14
                }

                Rectangle {
                    implicitWidth: label.implicitWidth + 16
                    implicitHeight: 22
                    radius: 4
                    color: button.containsMouse ? "#3b4a6b" : "#2c3444"

                    Text {
                        id: label
                        anchors.centerIn: parent
                        text: "Terminal"
                        color: "#f2f4f8"
                        font.pixelSize: 13
                    }

                    MouseArea {
                        id: button
                        anchors.fill: parent
                        hoverEnabled: true
                        onClicked: terminal.startDetached()
                    }
                }

                Item {
                    Layout.fillWidth: true
                }

                Text {
                    text: Qt.formatDateTime(clock.date, "ddd d MMM  hh:mm:ss")
                    color: "#f2f4f8"
                    font.pixelSize: 13
                }
            }
        }
    }

    SystemClock {
        id: clock
        precision: SystemClock.Seconds
    }

    Process {
        id: terminal
        command: ["ghostty", "--gtk-single-instance=false"]
    }
}
