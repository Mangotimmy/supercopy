#pragma once

#ifndef WIN32_LEAN_AND_MEAN
#define WIN32_LEAN_AND_MEAN
#endif
#ifndef NOMINMAX
#define NOMINMAX
#endif

#include <windows.h>
#include <string>
#include <utility>
#include <cstdint>
#include <system_error>

namespace supercopy {

// RAII wrapper for general Win32 HANDLEs (CloseHandle)
class ScopedHandle {
public:
    ScopedHandle() noexcept : m_handle(INVALID_HANDLE_VALUE) {}
    explicit ScopedHandle(HANDLE h) noexcept : m_handle(h) {}

    ~ScopedHandle() noexcept {
        Reset();
    }

    ScopedHandle(const ScopedHandle&) = delete;
    ScopedHandle& operator=(const ScopedHandle&) = delete;

    ScopedHandle(ScopedHandle&& other) noexcept : m_handle(other.m_handle) {
        other.m_handle = INVALID_HANDLE_VALUE;
    }

    ScopedHandle& operator=(ScopedHandle&& other) noexcept {
        if (this != &other) {
            Reset(other.m_handle);
            other.m_handle = INVALID_HANDLE_VALUE;
        }
        return *this;
    }

    bool IsValid() const noexcept {
        return m_handle != INVALID_HANDLE_VALUE && m_handle != NULL;
    }

    explicit operator bool() const noexcept {
        return IsValid();
    }

    HANDLE Get() const noexcept {
        return m_handle;
    }

    HANDLE* GetAddressOf() noexcept {
        return &m_handle;
    }

    HANDLE Release() noexcept {
        HANDLE temp = m_handle;
        m_handle = INVALID_HANDLE_VALUE;
        return temp;
    }

    void Reset(HANDLE h = INVALID_HANDLE_VALUE) noexcept {
        if (m_handle != INVALID_HANDLE_VALUE && m_handle != NULL) {
            CloseHandle(m_handle);
        }
        m_handle = h;
    }

private:
    HANDLE m_handle;
};

// RAII wrapper for FindFirstFile / FindNextFile search handles (FindClose)
class ScopedFindHandle {
public:
    ScopedFindHandle() noexcept : m_handle(INVALID_HANDLE_VALUE) {}
    explicit ScopedFindHandle(HANDLE h) noexcept : m_handle(h) {}

    ~ScopedFindHandle() noexcept {
        Reset();
    }

    ScopedFindHandle(const ScopedFindHandle&) = delete;
    ScopedFindHandle& operator=(const ScopedFindHandle&) = delete;

    ScopedFindHandle(ScopedFindHandle&& other) noexcept : m_handle(other.m_handle) {
        other.m_handle = INVALID_HANDLE_VALUE;
    }

    ScopedFindHandle& operator=(ScopedFindHandle&& other) noexcept {
        if (this != &other) {
            Reset(other.m_handle);
            other.m_handle = INVALID_HANDLE_VALUE;
        }
        return *this;
    }

    bool IsValid() const noexcept {
        return m_handle != INVALID_HANDLE_VALUE && m_handle != NULL;
    }

    explicit operator bool() const noexcept {
        return IsValid();
    }

    HANDLE Get() const noexcept {
        return m_handle;
    }

    HANDLE* GetAddressOf() noexcept {
        return &m_handle;
    }

    HANDLE Release() noexcept {
        HANDLE temp = m_handle;
        m_handle = INVALID_HANDLE_VALUE;
        return temp;
    }

    void Reset(HANDLE h = INVALID_HANDLE_VALUE) noexcept {
        if (m_handle != INVALID_HANDLE_VALUE && m_handle != NULL) {
            FindClose(m_handle);
        }
        m_handle = h;
    }

private:
    HANDLE m_handle;
};

// Minimal COM smart pointer for Direct2D / COM interfaces
template <typename T>
class ComPtr {
public:
    ComPtr() noexcept : m_ptr(nullptr) {}
    ComPtr(std::nullptr_t) noexcept : m_ptr(nullptr) {}

    explicit ComPtr(T* ptr) noexcept : m_ptr(ptr) {
        if (m_ptr) {
            m_ptr->AddRef();
        }
    }

    ~ComPtr() noexcept {
        Reset();
    }

    ComPtr(const ComPtr& other) noexcept : m_ptr(other.m_ptr) {
        if (m_ptr) {
            m_ptr->AddRef();
        }
    }

    ComPtr& operator=(const ComPtr& other) noexcept {
        if (this != &other) {
            Reset();
            m_ptr = other.m_ptr;
            if (m_ptr) {
                m_ptr->AddRef();
            }
        }
        return *this;
    }

    ComPtr(ComPtr&& other) noexcept : m_ptr(other.m_ptr) {
        other.m_ptr = nullptr;
    }

    ComPtr& operator=(ComPtr&& other) noexcept {
        if (this != &other) {
            Reset();
            m_ptr = other.m_ptr;
            other.m_ptr = nullptr;
        }
        return *this;
    }

    void Reset() noexcept {
        if (m_ptr) {
            m_ptr->Release();
            m_ptr = nullptr;
        }
    }

    void Attach(T* ptr) noexcept {
        Reset();
        m_ptr = ptr;
    }

    T* Detach() noexcept {
        T* temp = m_ptr;
        m_ptr = nullptr;
        return temp;
    }

    T* Get() const noexcept {
        return m_ptr;
    }

    T** GetAddressOf() noexcept {
        return &m_ptr;
    }

    T** ReleaseAndGetAddressOf() noexcept {
        Reset();
        return &m_ptr;
    }

    T* operator->() const noexcept {
        return m_ptr;
    }

    T& operator*() const noexcept {
        return *m_ptr;
    }

    explicit operator bool() const noexcept {
        return m_ptr != nullptr;
    }

private:
    T* m_ptr;
};

// Win32 error formatting helper
inline std::wstring FormatErrorMessage(DWORD errorCode) {
    if (errorCode == 0) {
        return L"Success";
    }

    LPWSTR buffer = nullptr;
    DWORD size = FormatMessageW(
        FORMAT_MESSAGE_ALLOCATE_BUFFER | FORMAT_MESSAGE_FROM_SYSTEM | FORMAT_MESSAGE_IGNORE_INSERTS,
        nullptr,
        errorCode,
        MAKELANGID(LANG_NEUTRAL, SUBLANG_DEFAULT),
        reinterpret_cast<LPWSTR>(&buffer),
        0,
        nullptr
    );

    if (size == 0 || buffer == nullptr) {
        return L"Error " + std::to_wstring(errorCode);
    }

    std::wstring message(buffer, size);
    LocalFree(buffer);

    while (!message.empty() && (message.back() == L'\r' || message.back() == L'\n' || message.back() == L' ')) {
        message.pop_back();
    }
    return message;
}

inline std::wstring GetLastErrorString() {
    return FormatErrorMessage(GetLastError());
}

} // namespace supercopy
