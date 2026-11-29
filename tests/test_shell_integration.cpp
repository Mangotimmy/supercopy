#include "catch.hpp"
#include "core/ShellIntegration.h"

using namespace supercopy;

TEST_CASE("Shell verb command lines are quoted and flag-correct", "[ShellIntegration]") {
    const std::wstring exe = L"C:\\Program Files\\SuperCopy\\SuperCopy.exe";
    REQUIRE(ShellIntegration::BuildVerbCommandLine(exe, false, L"%1").compare(
                L"\"C:\\Program Files\\SuperCopy\\SuperCopy.exe\" --sources \"%1\"") == 0);
    REQUIRE(ShellIntegration::BuildVerbCommandLine(exe, true, L"%1").compare(
                L"\"C:\\Program Files\\SuperCopy\\SuperCopy.exe\" --move --sources \"%1\"") == 0);
    REQUIRE(ShellIntegration::BuildVerbCommandLine(exe, false, L"%V").compare(
                L"\"C:\\Program Files\\SuperCopy\\SuperCopy.exe\" --sources \"%V\"") == 0);
}

TEST_CASE("Shell verb registry paths cover files, folders, backgrounds, drives", "[ShellIntegration]") {
    const std::wstring root = ShellIntegration::GetRegistryRoot();
    REQUIRE(root.compare(L"Software\\Classes") == 0);
    REQUIRE(ShellIntegration::TargetCount() == 4);
    REQUIRE(ShellIntegration::PlaceholderForTarget(2).compare(L"%V") == 0);
    REQUIRE(ShellIntegration::BuildVerbKeyPath(false, 0).compare(L"*\\shell\\SuperCopy") == 0);
    REQUIRE(ShellIntegration::BuildVerbKeyPath(false, 1).compare(
                L"Directory\\shell\\SuperCopy") == 0);
    REQUIRE(ShellIntegration::BuildVerbKeyPath(false, 2).compare(
                L"Directory\\Background\\shell\\SuperCopy") == 0);
    REQUIRE(ShellIntegration::BuildVerbKeyPath(false, 3).compare(L"Drive\\shell\\SuperCopy") == 0);
    REQUIRE(ShellIntegration::BuildVerbKeyPath(true, 0).compare(L"*\\shell\\SuperMove") == 0);
    REQUIRE(ShellIntegration::GetCommandKeyPath(false, 0).compare(
                L"*\\shell\\SuperCopy\\command") == 0);
    REQUIRE(ShellIntegration::GetCommandKeyPath(true, 3).compare(
                L"Drive\\shell\\SuperMove\\command") == 0);
    REQUIRE(ShellIntegration::GetSendToShortcutPath().compare(
                L"SuperCopy.lnk") != 0);
    REQUIRE(ShellIntegration::GetSendToShortcutPath().find(L"SuperCopy.lnk") != std::wstring::npos);
    REQUIRE(ShellIntegration::BuildSendToArguments().compare(L"--sources") == 0);
}

TEST_CASE("Shell verb set contains both copy and move verbs for every target", "[ShellIntegration]") {
    const std::vector<ShellVerb> verbs =
        ShellIntegration::BuildVerbs(L"C:\\Tools\\SuperCopy.exe");
    REQUIRE(verbs.size() == 8);
    int copyCount = 0;
    int moveCount = 0;
    for (const ShellVerb& verb : verbs) {
        REQUIRE(verb.commandLine.find(L"\"C:\\Tools\\SuperCopy.exe\"") != std::wstring::npos);
        if (verb.keyPath.find(L"SuperMove") != std::wstring::npos) {
            ++moveCount;
            REQUIRE(verb.commandLine.find(L"--move") != std::wstring::npos);
            REQUIRE(verb.displayName.compare(L"SuperMove to...") == 0);
        } else {
            ++copyCount;
            REQUIRE(verb.commandLine.find(L"--sources") != std::wstring::npos);
            REQUIRE(verb.displayName.compare(L"SuperCopy to...") == 0);
        }
    }
    REQUIRE(copyCount == 4);
    REQUIRE(moveCount == 4);
}
