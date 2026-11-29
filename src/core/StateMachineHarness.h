#pragma once

#ifndef WIN32_LEAN_AND_MEAN
#define WIN32_LEAN_AND_MEAN
#endif
#ifndef NOMINMAX
#define NOMINMAX
#endif

#include <windows.h>
#include <mutex>
#include <functional>
#include <string>

namespace supercopy {

enum class EngineState {
    Idle,
    Scanning,
    Queued,
    Copying,
    Paused,
    ConflictWait,
    Completed,
    Cancelled,
    Failed
};

using StateChangeCallback = std::function<void(EngineState oldState, EngineState newState)>;

class StateMachineHarness {
public:
    StateMachineHarness();
    explicit StateMachineHarness(EngineState initialState);

    // Queries current state thread-safely
    EngineState GetCurrentState() const;

    // Checks if transition from -> to is valid according to state rules
    static bool CanTransition(EngineState from, EngineState to);

    // Attempts transition. Returns true if valid and applied, false otherwise.
    bool TransitionTo(EngineState newState);

    // Forces reset to Idle
    void Reset();

    // Sets callback invoked on successful state transitions
    void SetStateChangeCallback(StateChangeCallback callback);

    // String conversion for logging and UI
    static const wchar_t* StateToString(EngineState state);

private:
    mutable std::mutex m_mutex;
    EngineState m_currentState;
    StateChangeCallback m_callback;
};

} // namespace supercopy
