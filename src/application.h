#pragma once
#include "rust/cxx.h"
#include <QApplication>
#include <QGuiApplication>
#include <QIcon>
#include <memory>
#include <vector>

inline std::unique_ptr<QGuiApplication> create_application(rust::Vec<rust::String> arguments, rust::Str version, rust::Str display_name) {
    static std::vector<QByteArray> storage;
    static std::vector<char*> argv;
    static int argc;
    for (const auto& argument : arguments) {
        storage.emplace_back(argument.data(), static_cast<qsizetype>(argument.size()));
    }
    for (auto& argument : storage) argv.push_back(argument.data());
    argv.push_back(nullptr);
    argc = static_cast<int>(storage.size());
    auto app = std::make_unique<QApplication>(argc, argv.data());
    app->setQuitOnLastWindowClosed(false);
    QGuiApplication::setDesktopFileName(QStringLiteral("net.skyarse.DownloadsTriage"));
    const auto name = QString::fromUtf8(display_name.data(), static_cast<qsizetype>(display_name.size()));
    QCoreApplication::setApplicationName(name);
    QGuiApplication::setApplicationDisplayName(name);
    QCoreApplication::setApplicationVersion(QString::fromUtf8(version.data(), static_cast<qsizetype>(version.size())));
    app->setWindowIcon(QIcon(QStringLiteral(":/icons/app.svg")));
    return app;
}
