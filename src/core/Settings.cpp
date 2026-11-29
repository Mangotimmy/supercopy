#include "Settings.h"

#include "Common.h"
#include "PathUtils.h"

#include <algorithm>
#include <atomic>
#include <cerrno>
#include <cstddef>
#include <cstdint>
#include <cstdlib>
#include <cstring>
#include <cwchar>
#include <functional>
#include <limits>
#include <string>
#include <utility>
#include <vector>

namespace supercopy {
namespace {

constexpr uint64_t kMinBufferBytes = 256ull * 1024ull;
constexpr uint64_t kMaxBufferBytes = 16ull * 1024ull * 1024ull;
constexpr uint64_t kMaxSmallFileBytes = 16ull * 1024ull * 1024ull;
constexpr size_t kMaxSettingsFileBytes = 1024ull * 1024ull;

std::wstring GetEnvironmentString(const wchar_t* name) {
    const DWORD required = GetEnvironmentVariableW(name, nullptr, 0);
    if (required == 0) {
        return std::wstring();
    }
    std::wstring value(static_cast<size_t>(required), L'\0');
    const DWORD written = GetEnvironmentVariableW(name, value.data(), required);
    if (written == 0 || written >= required) {
        return std::wstring();
    }
    value.resize(static_cast<size_t>(written));
    return value;
}

std::string WideToUtf8(const std::wstring& text) {
    if (text.empty()) {
        return std::string();
    }
    const int required = WideCharToMultiByte(CP_UTF8, 0, text.data(),
                                             static_cast<int>(text.size()), nullptr, 0, nullptr,
                                             nullptr);
    if (required <= 0) {
        return std::string();
    }
    std::string result(static_cast<size_t>(required), '\0');
    if (WideCharToMultiByte(CP_UTF8, 0, text.data(), static_cast<int>(text.size()), result.data(),
                            required, nullptr, nullptr) != required) {
        return std::string();
    }
    return result;
}

bool Utf8ToWide(const std::string& text, std::wstring& out) {
    out.clear();
    if (text.empty()) {
        return true;
    }
    const int required = MultiByteToWideChar(CP_UTF8, MB_ERR_INVALID_CHARS, text.data(),
                                             static_cast<int>(text.size()), nullptr, 0);
    if (required <= 0) {
        return false;
    }
    std::wstring result(static_cast<size_t>(required), L'\0');
    if (MultiByteToWideChar(CP_UTF8, MB_ERR_INVALID_CHARS, text.data(),
                            static_cast<int>(text.size()), result.data(), required) != required) {
        return false;
    }
    out = std::move(result);
    return true;
}

void AppendUtf8CodePoint(uint32_t codePoint, std::string& out) {
    if (codePoint <= 0x7F) {
        out.push_back(static_cast<char>(codePoint));
    } else if (codePoint <= 0x7FF) {
        out.push_back(static_cast<char>(0xC0u | (codePoint >> 6)));
        out.push_back(static_cast<char>(0x80u | (codePoint & 0x3Fu)));
    } else if (codePoint <= 0xFFFF) {
        out.push_back(static_cast<char>(0xE0u | (codePoint >> 12)));
        out.push_back(static_cast<char>(0x80u | ((codePoint >> 6) & 0x3Fu)));
        out.push_back(static_cast<char>(0x80u | (codePoint & 0x3Fu)));
    } else if (codePoint <= 0x10FFFF) {
        out.push_back(static_cast<char>(0xF0u | (codePoint >> 18)));
        out.push_back(static_cast<char>(0x80u | ((codePoint >> 12) & 0x3Fu)));
        out.push_back(static_cast<char>(0x80u | ((codePoint >> 6) & 0x3Fu)));
        out.push_back(static_cast<char>(0x80u | (codePoint & 0x3Fu)));
    }
}

void AppendJsonString(const std::string& utf8, std::string& out) {
    out.push_back('"');
    for (const unsigned char byte : utf8) {
        switch (byte) {
        case '"': out += "\\\""; break;
        case '\\': out += "\\\\"; break;
        case '\b': out += "\\b"; break;
        case '\f': out += "\\f"; break;
        case '\n': out += "\\n"; break;
        case '\r': out += "\\r"; break;
        case '\t': out += "\\t"; break;
        default:
            if (byte < 0x20) {
                static const char kHex[] = "0123456789abcdef";
                out += "\\u00";
                out.push_back(kHex[(byte >> 4) & 0x0F]);
                out.push_back(kHex[byte & 0x0F]);
            } else {
                out.push_back(static_cast<char>(byte));
            }
            break;
        }
    }
    out.push_back('"');
}

std::wstring KeyLabel(const std::string& key) {
    std::wstring wide;
    if (!Utf8ToWide(key, wide)) {
        wide = L"?";
    }
    return wide;
}

// Minimal strict JSON reader for the settings object. Supports the full escape set, UTF-8
// strings and unknown-key skipping; integers are parsed without floating point.
class JsonReader {
public:
    JsonReader(const std::string& text, std::wstring& error) : m_text(text), m_error(error) {}

    bool ParseTopLevelObject(const std::function<bool(const std::string&)>& handler) {
        SkipWhitespace();
        if (!Consume('{')) {
            return Fail(L"settings: expected a JSON object");
        }
        SkipWhitespace();
        if (Consume('}')) {
            return Finish();
        }
        // Duplicate keys: the last occurrence wins (each occurrence is applied in order), which
        // matches the common nlohmann/json behaviour for objects.
        for (;;) {
            SkipWhitespace();
            std::string key;
            if (!ParseString(key)) {
                return false;
            }
            SkipWhitespace();
            if (!Consume(':')) {
                return Fail(L"settings: expected ':' after a key");
            }
            SkipWhitespace();
            if (!handler(key)) {
                return false;
            }
            SkipWhitespace();
            if (Consume(',')) {
                continue;
            }
            if (Consume('}')) {
                return Finish();
            }
            return Fail(L"settings: expected ',' or '}'");
        }
    }

    bool SkipValue(int depth = 0) {
        if (depth > 32) {
            return Fail(L"settings: JSON nesting is too deep (max 32 levels)");
        }
        SkipWhitespace();
        if (m_pos >= m_text.size()) {
            return Fail(L"settings: unexpected end of JSON");
        }
        const char current = m_text[m_pos];
        if (current == '"') {
            std::string ignored;
            return ParseString(ignored);
        }
        if (current == '{' || current == '[') {
            const char closeChar = current == '{' ? '}' : ']';
            ++m_pos;
            SkipWhitespace();
            if (Consume(closeChar)) {
                return true;
            }
            for (;;) {
                SkipWhitespace();
                if (current == '{') {
                    std::string key;
                    if (!ParseString(key)) {
                        return false;
                    }
                    SkipWhitespace();
                    if (!Consume(':')) {
                        return Fail(L"settings: expected ':' after a key");
                    }
                }
                if (!SkipValue(depth + 1)) {
                    return false;
                }
                SkipWhitespace();
                if (Consume(',')) {
                    continue;
                }
                if (Consume(closeChar)) {
                    return true;
                }
                return Fail(L"settings: expected ',' or a closing bracket");
            }
        }
        if (current == 't' && ConsumeLiteral("true")) {
            return true;
        }
        if (current == 'f' && ConsumeLiteral("false")) {
            return true;
        }
        if (current == 'n' && ConsumeLiteral("null")) {
            return true;
        }
        std::string ignored;
        return ParseNumber(ignored);
    }

    bool ReadInt(const std::string& key, int& value, int minValue, int maxValue) {
        std::int64_t parsed = 0;
        if (!ReadIntegerToken(key, parsed)) {
            return false;
        }
        if (parsed < static_cast<std::int64_t>(minValue) ||
            parsed > static_cast<std::int64_t>(maxValue)) {
            return FieldError(key, L"is out of range");
        }
        value = static_cast<int>(parsed);
        return true;
    }

    bool ReadUInt64(const std::string& key, uint64_t& value, uint64_t minValue,
                    uint64_t maxValue) {
        std::string token;
        if (!ParseNumber(token)) {
            return false;
        }
        if (token.find_first_of(".eE") != std::string::npos) {
            return FieldError(key, L"must be an integer");
        }
        if (!token.empty() && token[0] == '-') {
            return FieldError(key, L"must be a non-negative integer");
        }
        errno = 0;
        char* end = nullptr;
        const unsigned long long parsed = std::strtoull(token.c_str(), &end, 10);
        if (errno == ERANGE || end == token.c_str() || *end != '\0') {
            return FieldError(key, L"is not a valid integer");
        }
        if (parsed < minValue || parsed > maxValue) {
            return FieldError(key, L"is out of range");
        }
        value = static_cast<uint64_t>(parsed);
        return true;
    }

    bool ReadBool(const std::string& key, bool& value) {
        if (ConsumeLiteral("true")) {
            value = true;
            return true;
        }
        if (ConsumeLiteral("false")) {
            value = false;
            return true;
        }
        return FieldError(key, L"must be true or false");
    }

    bool ReadWideString(const std::string& key, std::wstring& value) {
        std::string utf8;
        if (!ParseString(utf8)) {
            return false;
        }
        std::wstring wide;
        if (!Utf8ToWide(utf8, wide)) {
            return FieldError(key, L"must be valid UTF-8 text");
        }
        // c_str()-based Win32 APIs would silently truncate at an embedded NUL (PH2-9).
        if (wide.find(L'\0') != std::wstring::npos) {
            return FieldError(key, L"must not contain NUL characters");
        }
        value = std::move(wide);
        return true;
    }

    bool ReadPolicy(const std::string& key, ConflictPolicy& value) {
        std::string name;
        if (!ParseString(name)) {
            return false;
        }
        bool recognized = false;
        const ConflictPolicy parsed = Settings::ConflictPolicyFromName(name, &recognized);
        if (!recognized) {
            return FieldError(key, L"is not a known conflict policy");
        }
        value = parsed;
        return true;
    }

private:
    bool Finish() {
        SkipWhitespace();
        if (m_pos != m_text.size()) {
            return Fail(L"settings: trailing characters after the JSON object");
        }
        return true;
    }

    bool FieldError(const std::string& key, const wchar_t* detail) {
        if (m_error.empty()) {
            m_error = L"settings: field '" + KeyLabel(key) + L"' " + detail;
        }
        return false;
    }

    bool Fail(const std::wstring& message) {
        if (m_error.empty()) {
            m_error = message;
        }
        return false;
    }

    void SkipWhitespace() {
        while (m_pos < m_text.size()) {
            const char c = m_text[m_pos];
            if (c == ' ' || c == '\t' || c == '\n' || c == '\r') {
                ++m_pos;
            } else {
                break;
            }
        }
    }

    bool Consume(char expected) {
        if (m_pos < m_text.size() && m_text[m_pos] == expected) {
            ++m_pos;
            return true;
        }
        return false;
    }

    bool ConsumeLiteral(const char* literal) {
        const size_t length = std::strlen(literal);
        if (m_text.compare(m_pos, length, literal) == 0) {
            m_pos += length;
            return true;
        }
        return false;
    }

    bool ParseHex4(uint32_t& value) {
        if (m_pos + 4 > m_text.size()) {
            return Fail(L"settings: truncated unicode escape");
        }
        value = 0;
        for (int index = 0; index < 4; ++index) {
            const char digit = m_text[m_pos++];
            uint32_t nibble = 0;
            if (digit >= '0' && digit <= '9') {
                nibble = static_cast<uint32_t>(digit - '0');
            } else if (digit >= 'a' && digit <= 'f') {
                nibble = static_cast<uint32_t>(digit - 'a' + 10);
            } else if (digit >= 'A' && digit <= 'F') {
                nibble = static_cast<uint32_t>(digit - 'A' + 10);
            } else {
                return Fail(L"settings: invalid \\u escape");
            }
            value = (value << 4) | nibble;
        }
        return true;
    }

    bool ParseString(std::string& out) {
        if (!Consume('"')) {
            return Fail(L"settings: expected a JSON string");
        }
        out.clear();
        while (m_pos < m_text.size()) {
            const unsigned char byte = static_cast<unsigned char>(m_text[m_pos++]);
            if (byte == '"') {
                return true;
            }
            if (byte < 0x20) {
                return Fail(L"settings: control character in a JSON string");
            }
            if (byte != '\\') {
                out.push_back(static_cast<char>(byte));
                continue;
            }
            if (m_pos >= m_text.size()) {
                return Fail(L"settings: truncated escape sequence");
            }
            const char escape = m_text[m_pos++];
            switch (escape) {
            case '"': out.push_back('"'); break;
            case '\\': out.push_back('\\'); break;
            case '/': out.push_back('/'); break;
            case 'b': out.push_back('\b'); break;
            case 'f': out.push_back('\f'); break;
            case 'n': out.push_back('\n'); break;
            case 'r': out.push_back('\r'); break;
            case 't': out.push_back('\t'); break;
            case 'u': {
                uint32_t codePoint = 0;
                if (!ParseHex4(codePoint)) {
                    return false;
                }
                if (codePoint >= 0xD800 && codePoint <= 0xDBFF) {
                    if (m_pos + 1 < m_text.size() && m_text[m_pos] == '\\' &&
                        m_text[m_pos + 1] == 'u') {
                        m_pos += 2;
                        uint32_t low = 0;
                        if (!ParseHex4(low)) {
                            return false;
                        }
                        if (low < 0xDC00 || low > 0xDFFF) {
                            return Fail(L"settings: invalid UTF-16 surrogate pair");
                        }
                        codePoint = 0x10000u + ((codePoint - 0xD800u) << 10) +
                                    (low - 0xDC00u);
                    } else {
                        return Fail(L"settings: incomplete UTF-16 surrogate pair");
                    }
                } else if (codePoint >= 0xDC00 && codePoint <= 0xDFFF) {
                    return Fail(L"settings: lone UTF-16 low surrogate");
                }
                AppendUtf8CodePoint(codePoint, out);
                break;
            }
            default:
                return Fail(L"settings: invalid escape sequence");
            }
        }
        return Fail(L"settings: unterminated JSON string");
    }

    bool ParseNumber(std::string& token) {
        const size_t start = m_pos;
        if (m_pos < m_text.size() && m_text[m_pos] == '-') {
            ++m_pos;
        }
        if (m_pos >= m_text.size() || m_text[m_pos] < '0' || m_text[m_pos] > '9') {
            return Fail(L"settings: invalid JSON number");
        }
        if (m_text[m_pos] == '0') {
            ++m_pos;
        } else {
            while (m_pos < m_text.size() && m_text[m_pos] >= '0' && m_text[m_pos] <= '9') {
                ++m_pos;
            }
        }
        if (m_pos < m_text.size() && m_text[m_pos] == '.') {
            ++m_pos;
            if (m_pos >= m_text.size() || m_text[m_pos] < '0' || m_text[m_pos] > '9') {
                return Fail(L"settings: invalid JSON number fraction");
            }
            while (m_pos < m_text.size() && m_text[m_pos] >= '0' && m_text[m_pos] <= '9') {
                ++m_pos;
            }
        }
        if (m_pos < m_text.size() && (m_text[m_pos] == 'e' || m_text[m_pos] == 'E')) {
            ++m_pos;
            if (m_pos < m_text.size() && (m_text[m_pos] == '+' || m_text[m_pos] == '-')) {
                ++m_pos;
            }
            if (m_pos >= m_text.size() || m_text[m_pos] < '0' || m_text[m_pos] > '9') {
                return Fail(L"settings: invalid JSON number exponent");
            }
            while (m_pos < m_text.size() && m_text[m_pos] >= '0' && m_text[m_pos] <= '9') {
                ++m_pos;
            }
        }
        token.assign(m_text, start, m_pos - start);
        return true;
    }

    bool ReadIntegerToken(const std::string& key, std::int64_t& value) {
        std::string token;
        if (!ParseNumber(token)) {
            return false;
        }
        if (token.find_first_of(".eE") != std::string::npos) {
            return FieldError(key, L"must be an integer");
        }
        errno = 0;
        char* end = nullptr;
        const long long parsed = std::strtoll(token.c_str(), &end, 10);
        if (errno == ERANGE || end == token.c_str() || *end != '\0') {
            return FieldError(key, L"is not a valid integer");
        }
        value = static_cast<std::int64_t>(parsed);
        return true;
    }

    const std::string& m_text;
    std::wstring& m_error;
    size_t m_pos = 0;
};

std::wstring NormalizeIoPath(const std::wstring& path) {
    // ToExtendedPath must see an absolute path: resolve relative paths first (PH2-11).
    return PathUtils::ToExtendedPath(PathUtils::NormalizePath(path));
}

std::wstring MakeUniqueTempPath(const std::wstring& targetPath) {
    static std::atomic<unsigned int> counter{ 0 };
    const unsigned int index = counter.fetch_add(1, std::memory_order_relaxed);
    return targetPath + L"." + std::to_wstring(GetCurrentProcessId()) + L"." +
           std::to_wstring(index) + L".tmp";
}

uint64_t FileTimeToTicks(const FILETIME& value) {
    ULARGE_INTEGER ticks{};
    ticks.LowPart = value.dwLowDateTime;
    ticks.HighPart = value.dwHighDateTime;
    return ticks.QuadPart;
}

uint64_t OneHourAgoTicks() {
    FILETIME now{};
    GetSystemTimeAsFileTime(&now);
    const uint64_t ticks = FileTimeToTicks(now);
    const uint64_t oneHour = 3600ull * 10000000ull;
    return ticks > oneHour ? ticks - oneHour : 0;
}

void SweepStaleTemps(const std::wstring& targetPath) {
    const std::wstring directory = PathUtils::GetParentDirectory(targetPath);
    const std::wstring fileName = PathUtils::GetFileName(targetPath);
    if (directory.empty() || fileName.empty()) {
        return;
    }
    const uint64_t cutoff = OneHourAgoTicks();
    const std::wstring pattern = PathUtils::CombinePath(directory, fileName + L".*.tmp");
    WIN32_FIND_DATAW data{};
    HANDLE find = FindFirstFileW(PathUtils::ToExtendedPath(pattern).c_str(), &data);
    if (find != INVALID_HANDLE_VALUE) {
        do {
            if ((data.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY) != 0) {
                continue;
            }
            if (FileTimeToTicks(data.ftLastWriteTime) >= cutoff) {
                continue; // a live instance may still be writing it
            }
            const std::wstring stale = PathUtils::CombinePath(directory, data.cFileName);
            DeleteFileW(PathUtils::ToExtendedPath(stale).c_str());
        } while (FindNextFileW(find, &data) != FALSE);
        FindClose(find);
    }
    // Legacy fixed temp name from older builds.
    const std::wstring legacyTemp = targetPath + L".tmp";
    WIN32_FILE_ATTRIBUTE_DATA attributes{};
    if (GetFileAttributesExW(PathUtils::ToExtendedPath(legacyTemp).c_str(), GetFileExInfoStandard,
                             &attributes) != FALSE &&
        FileTimeToTicks(attributes.ftLastWriteTime) < cutoff) {
        DeleteFileW(PathUtils::ToExtendedPath(legacyTemp).c_str());
    }
}

bool WriteFileBytes(const std::wstring& path, const std::string& bytes, std::wstring* error) {
    ScopedHandle file(CreateFileW(NormalizeIoPath(path).c_str(), GENERIC_WRITE, 0,
                                  nullptr, CREATE_ALWAYS, FILE_ATTRIBUTE_NORMAL, nullptr));
    if (!file.IsValid()) {
        if (error != nullptr) {
            *error = L"settings: cannot write '" + path + L"': " + GetLastErrorString();
        }
        return false;
    }
    size_t written = 0;
    while (written < bytes.size()) {
        const DWORD chunk = static_cast<DWORD>(
            std::min<size_t>(bytes.size() - written, 1024ull * 1024ull));
        DWORD bytesWritten = 0;
        if (WriteFile(file.Get(), bytes.data() + written, chunk, &bytesWritten, nullptr) == FALSE ||
            bytesWritten != chunk) {
            if (error != nullptr) {
                *error = L"settings: write failed for '" + path + L"': " + GetLastErrorString();
            }
            return false;
        }
        written += bytesWritten;
    }
    if (FlushFileBuffers(file.Get()) == FALSE) {
        if (error != nullptr) {
            *error = L"settings: flush failed for '" + path + L"': " + GetLastErrorString();
        }
        return false;
    }
    return true;
}

bool ReadFileBytes(const std::wstring& path, std::string& bytes, std::wstring* error) {
    ScopedHandle file(CreateFileW(NormalizeIoPath(path).c_str(), GENERIC_READ,
                                  FILE_SHARE_READ | FILE_SHARE_WRITE, nullptr, OPEN_EXISTING,
                                  FILE_ATTRIBUTE_NORMAL, nullptr));
    if (!file.IsValid()) {
        if (error != nullptr) {
            *error = L"settings: cannot read '" + path + L"': " + GetLastErrorString();
        }
        return false;
    }
    LARGE_INTEGER size{};
    if (GetFileSizeEx(file.Get(), &size) == FALSE) {
        if (error != nullptr) {
            *error = L"settings: cannot measure '" + path + L"': " + GetLastErrorString();
        }
        return false;
    }
    if (size.QuadPart < 0 ||
        static_cast<uint64_t>(size.QuadPart) > kMaxSettingsFileBytes) {
        if (error != nullptr) {
            *error = L"settings: file is too large: '" + path + L"'";
        }
        return false;
    }
    bytes.assign(static_cast<size_t>(size.QuadPart), '\0');
    size_t read = 0;
    while (read < bytes.size()) {
        const DWORD chunk = static_cast<DWORD>(
            std::min<size_t>(bytes.size() - read, 1024ull * 1024ull));
        DWORD bytesRead = 0;
        if (ReadFile(file.Get(), bytes.data() + read, chunk, &bytesRead, nullptr) == FALSE) {
            if (error != nullptr) {
                *error = L"settings: read failed for '" + path + L"': " + GetLastErrorString();
            }
            return false;
        }
        if (bytesRead == 0) {
            break;
        }
        read += bytesRead;
    }
    bytes.resize(read);
    return true;
}

} // namespace

void Settings::Clamp() {
    workers = std::clamp(workers, 0, 32);
    bufferBytes = std::clamp<uint64_t>(bufferBytes, kMinBufferBytes, kMaxBufferBytes);
    smallFileBytes = std::clamp<uint64_t>(smallFileBytes, 0, kMaxSmallFileBytes);
    if (!IsValidConflictPolicy(defaultConflictPolicy)) {
        defaultConflictPolicy = ConflictPolicy::Overwrite;
    }
    if (_wcsicmp(verifyAlgorithm.c_str(), L"SHA256") != 0) {
        verifyAlgorithm = L"SHA256";
    }
    retryCount = std::clamp(retryCount, 0, 10);
    retryDelayMs = std::min<uint32_t>(retryDelayMs, 60000);
    networkTimeoutMs = std::clamp<uint32_t>(networkTimeoutMs, 1000, 600000);
    logVerbosity = std::clamp(logVerbosity, 0, 3);
}

Settings Settings::Defaults() {
    return Settings{};
}

std::wstring Settings::DefaultConfigDirectory() {
    std::wstring appData = GetEnvironmentString(L"APPDATA");
    if (appData.empty()) {
        const std::wstring profile = GetEnvironmentString(L"USERPROFILE");
        if (!profile.empty()) {
            appData = PathUtils::CombinePath(profile, L"AppData\\Roaming");
        }
    }
    if (appData.empty()) {
        wchar_t tempPath[MAX_PATH] = { 0 };
        const DWORD length = GetTempPathW(MAX_PATH, tempPath);
        if (length > 0 && length < MAX_PATH) {
            appData.assign(tempPath, length);
        }
    }
    if (appData.empty()) {
        return std::wstring();
    }
    return PathUtils::CombinePath(appData, L"SuperCopy");
}

std::wstring Settings::DefaultStoragePath() {
    const std::wstring directory = DefaultConfigDirectory();
    if (directory.empty()) {
        return std::wstring();
    }
    return PathUtils::CombinePath(directory, L"settings.json");
}

std::string Settings::ConflictPolicyToName(ConflictPolicy policy) {
    switch (policy) {
    case ConflictPolicy::Skip: return "skip";
    case ConflictPolicy::Rename: return "rename";
    case ConflictPolicy::Ask: return "ask";
    case ConflictPolicy::Overwrite:
    default: return "overwrite";
    }
}

ConflictPolicy Settings::ConflictPolicyFromName(const std::string& name, bool* recognized) {
    if (recognized != nullptr) {
        *recognized = true;
    }
    if (name == "overwrite") {
        return ConflictPolicy::Overwrite;
    }
    if (name == "skip") {
        return ConflictPolicy::Skip;
    }
    if (name == "rename") {
        return ConflictPolicy::Rename;
    }
    if (name == "ask") {
        return ConflictPolicy::Ask;
    }
    if (recognized != nullptr) {
        *recognized = false;
    }
    return ConflictPolicy::Overwrite;
}

bool Settings::IsValidConflictPolicy(ConflictPolicy policy) {
    switch (policy) {
    case ConflictPolicy::Overwrite:
    case ConflictPolicy::Skip:
    case ConflictPolicy::Rename:
    case ConflictPolicy::Ask:
        return true;
    }
    return false;
}

std::string Settings::ToJson() const {
    Settings copy = *this;
    copy.Clamp();

    std::vector<std::pair<std::string, std::string>> fields;
    const auto addInt = [&fields](const char* name, long long value) {
        fields.emplace_back(name, std::to_string(value));
    };
    const auto addUInt = [&fields](const char* name, unsigned long long value) {
        fields.emplace_back(name, std::to_string(value));
    };
    const auto addBool = [&fields](const char* name, bool value) {
        fields.emplace_back(name, value ? "true" : "false");
    };
    const auto addString = [&fields](const char* name, const std::wstring& value) {
        std::string encoded;
        AppendJsonString(WideToUtf8(value), encoded);
        fields.emplace_back(name, encoded);
    };
    const auto addRaw = [&fields](const char* name, const std::string& rawJson) {
        fields.emplace_back(name, rawJson);
    };

    addInt("schemaVersion", 1);
    addInt("workers", copy.workers);
    addUInt("bufferBytes", copy.bufferBytes);
    addUInt("smallFileBytes", copy.smallFileBytes);
    addRaw("defaultConflictPolicy",
           std::string("\"") + ConflictPolicyToName(copy.defaultConflictPolicy) + "\"");
    addBool("verifyByDefault", copy.verifyByDefault);
    addString("verifyAlgorithm", copy.verifyAlgorithm);
    addBool("minimizeToTray", copy.minimizeToTray);
    addBool("closeToTray", copy.closeToTray);
    addBool("showNotifications", copy.showNotifications);
    addBool("soundEnabled", copy.soundEnabled);
    addInt("retryCount", copy.retryCount);
    addUInt("retryDelayMs", copy.retryDelayMs);
    addUInt("networkTimeoutMs", copy.networkTimeoutMs);
    addBool("preserveTimestamps", copy.preserveTimestamps);
    addBool("preserveAttributes", copy.preserveAttributes);
    addBool("preserveAcl", copy.preserveAcl);
    addBool("preserveOwner", copy.preserveOwner);
    addString("logPath", copy.logPath);
    addInt("logVerbosity", copy.logVerbosity);
    addBool("checkForUpdates", copy.checkForUpdates);
    addString("updateFeedUrl", copy.updateFeedUrl);

    std::string json = "{\n";
    for (size_t index = 0; index < fields.size(); ++index) {
        json += "  \"";
        json += fields[index].first;
        json += "\": ";
        json += fields[index].second;
        if (index + 1 < fields.size()) {
            json += ',';
        }
        json += '\n';
    }
    json += "}\n";
    return json;
}

bool Settings::FromJson(const std::string& json, Settings& out, std::wstring* error) {
    std::wstring localError;
    std::wstring& errorRef = (error != nullptr) ? *error : localError;
    errorRef.clear();

    // Tolerate a UTF-8 BOM (Notepad and many editors write one).
    std::string jsonText = json;
    if (jsonText.size() >= 3 && static_cast<unsigned char>(jsonText[0]) == 0xEF &&
        static_cast<unsigned char>(jsonText[1]) == 0xBB &&
        static_cast<unsigned char>(jsonText[2]) == 0xBF) {
        jsonText.erase(0, 3);
    }

    Settings parsed = Settings::Defaults();
    JsonReader reader(jsonText, errorRef);
    const bool ok = reader.ParseTopLevelObject([&reader, &parsed](const std::string& key) -> bool {
        if (key == "workers") {
            return reader.ReadInt(key, parsed.workers, -1000, 1000);
        }
        if (key == "bufferBytes") {
            return reader.ReadUInt64(key, parsed.bufferBytes, 0,
                                     std::numeric_limits<uint64_t>::max());
        }
        if (key == "smallFileBytes") {
            return reader.ReadUInt64(key, parsed.smallFileBytes, 0,
                                     std::numeric_limits<uint64_t>::max());
        }
        if (key == "defaultConflictPolicy") {
            return reader.ReadPolicy(key, parsed.defaultConflictPolicy);
        }
        if (key == "verifyByDefault") {
            return reader.ReadBool(key, parsed.verifyByDefault);
        }
        if (key == "verifyAlgorithm") {
            return reader.ReadWideString(key, parsed.verifyAlgorithm);
        }
        if (key == "minimizeToTray") {
            return reader.ReadBool(key, parsed.minimizeToTray);
        }
        if (key == "closeToTray") {
            return reader.ReadBool(key, parsed.closeToTray);
        }
        if (key == "showNotifications") {
            return reader.ReadBool(key, parsed.showNotifications);
        }
        if (key == "soundEnabled") {
            return reader.ReadBool(key, parsed.soundEnabled);
        }
        if (key == "retryCount") {
            return reader.ReadInt(key, parsed.retryCount, -1000, 1000);
        }
        if (key == "retryDelayMs") {
            uint64_t value = parsed.retryDelayMs;
            if (!reader.ReadUInt64(key, value, 0, std::numeric_limits<uint32_t>::max())) {
                return false;
            }
            parsed.retryDelayMs = static_cast<uint32_t>(value);
            return true;
        }
        if (key == "networkTimeoutMs") {
            uint64_t value = parsed.networkTimeoutMs;
            if (!reader.ReadUInt64(key, value, 0, std::numeric_limits<uint32_t>::max())) {
                return false;
            }
            parsed.networkTimeoutMs = static_cast<uint32_t>(value);
            return true;
        }
        if (key == "preserveTimestamps") {
            return reader.ReadBool(key, parsed.preserveTimestamps);
        }
        if (key == "preserveAttributes") {
            return reader.ReadBool(key, parsed.preserveAttributes);
        }
        if (key == "preserveAcl") {
            return reader.ReadBool(key, parsed.preserveAcl);
        }
        if (key == "preserveOwner") {
            return reader.ReadBool(key, parsed.preserveOwner);
        }
        if (key == "logPath") {
            return reader.ReadWideString(key, parsed.logPath);
        }
        if (key == "logVerbosity") {
            return reader.ReadInt(key, parsed.logVerbosity, -1000, 1000);
        }
        if (key == "checkForUpdates") {
            return reader.ReadBool(key, parsed.checkForUpdates);
        }
        if (key == "updateFeedUrl") {
            return reader.ReadWideString(key, parsed.updateFeedUrl);
        }
        return reader.SkipValue(); // forward-compatible: unknown keys are ignored
    });
    if (!ok) {
        return false;
    }
    parsed.Clamp();
    out = parsed;
    return true;
}

bool Settings::SaveToFile(const std::wstring& path, std::wstring* error) const {
    if (error != nullptr) {
        error->clear();
    }
    if (path.empty()) {
        if (error != nullptr) {
            *error = L"settings: empty storage path";
        }
        return false;
    }
    Settings copy = *this;
    copy.Clamp();
    const std::string json = copy.ToJson();

    const std::wstring normalizedPath = PathUtils::NormalizePath(path);
    const std::wstring directory = PathUtils::GetParentDirectory(normalizedPath);
    if (!directory.empty() && !PathUtils::EnsureDirectoryExists(directory)) {
        if (error != nullptr) {
            *error = L"settings: cannot create '" + directory + L"': " + GetLastErrorString();
        }
        return false;
    }

    SweepStaleTemps(normalizedPath);
    const std::wstring tempPath = MakeUniqueTempPath(normalizedPath);
    if (!WriteFileBytes(tempPath, json, error)) {
        DeleteFileW(NormalizeIoPath(tempPath).c_str());
        return false;
    }
    const std::wstring tempExtended = NormalizeIoPath(tempPath);
    const std::wstring targetExtended = NormalizeIoPath(normalizedPath);
    if (MoveFileExW(tempExtended.c_str(), targetExtended.c_str(),
                    MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH) == FALSE) {
        if (error != nullptr) {
            *error = L"settings: cannot replace '" + path + L"': " + GetLastErrorString();
        }
        DeleteFileW(tempExtended.c_str());
        return false;
    }
    return true;
}

bool Settings::BackupCorruptFile(const std::wstring& path) {
    if (path.empty()) {
        return false;
    }
    const std::wstring normalized = PathUtils::NormalizePath(path);
    if (!PathUtils::FileExists(normalized)) {
        return false;
    }
    std::wstring backupPath = normalized + L".bad";
    for (int attempt = 1; attempt < 100; ++attempt) {
        if (!PathUtils::FileExists(backupPath)) {
            break;
        }
        backupPath = normalized + L".bad." + std::to_wstring(attempt);
    }
    return MoveFileExW(NormalizeIoPath(normalized).c_str(), NormalizeIoPath(backupPath).c_str(),
                       MOVEFILE_WRITE_THROUGH) != FALSE;
}

bool Settings::LoadFromFile(const std::wstring& path, Settings& out, std::wstring* error) {
    if (error != nullptr) {
        error->clear();
    }
    if (path.empty()) {
        out = Settings::Defaults();
        if (error != nullptr) {
            *error = L"settings: empty storage path";
        }
        return false;
    }
    const std::wstring normalizedPath = PathUtils::NormalizePath(path);
    if (!PathUtils::FileExists(normalizedPath)) {
        out = Settings::Defaults();
        return true; // no settings yet: defaults, not an error
    }
    std::string json;
    if (!ReadFileBytes(normalizedPath, json, error)) {
        out = Settings::Defaults();
        return false;
    }
    Settings parsed;
    if (!FromJson(json, parsed, error)) {
        out = Settings::Defaults();
        return false;
    }
    out = parsed;
    return true;
}

bool Settings::Save(std::wstring* error) const {
    return SaveToFile(DefaultStoragePath(), error);
}

bool Settings::Load(Settings& out, std::wstring* error) {
    return LoadFromFile(DefaultStoragePath(), out, error);
}

} // namespace supercopy
