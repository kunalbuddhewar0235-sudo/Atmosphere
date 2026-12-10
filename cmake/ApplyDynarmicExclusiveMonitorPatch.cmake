function(peanuts_apply_dynarmic_exclusive_monitor_patch dynarmic_source_dir)
    if(NOT IS_DIRECTORY "${dynarmic_source_dir}")
        message(FATAL_ERROR "Dynarmic source directory is missing: ${dynarmic_source_dir}")
    endif()

    set(_peanuts_dynarmic_patch
        "${CMAKE_CURRENT_FUNCTION_LIST_DIR}/patches/dynarmic-exclusive-monitor-transaction.patch")

    execute_process(
        COMMAND git apply --check "${_peanuts_dynarmic_patch}"
        WORKING_DIRECTORY "${dynarmic_source_dir}"
        RESULT_VARIABLE _peanuts_patch_check
        OUTPUT_QUIET
        ERROR_VARIABLE _peanuts_patch_error
    )

    if(_peanuts_patch_check EQUAL 0)
        execute_process(
            COMMAND git apply "${_peanuts_dynarmic_patch}"
            WORKING_DIRECTORY "${dynarmic_source_dir}"
            RESULT_VARIABLE _peanuts_patch_apply
            OUTPUT_QUIET
            ERROR_VARIABLE _peanuts_apply_error
        )
        if(NOT _peanuts_patch_apply EQUAL 0)
            message(FATAL_ERROR "Unable to apply the pinned Dynarmic exclusive-monitor patch: ${_peanuts_apply_error}")
        endif()
    else()
        execute_process(
            COMMAND git apply --reverse --check "${_peanuts_dynarmic_patch}"
            WORKING_DIRECTORY "${dynarmic_source_dir}"
            RESULT_VARIABLE _peanuts_patch_reversed
            OUTPUT_QUIET
            ERROR_QUIET
        )
        if(NOT _peanuts_patch_reversed EQUAL 0)
            message(FATAL_ERROR
                "Pinned Dynarmic source does not match the expected patch context. "
                "Forward check: ${_peanuts_patch_error}")
        endif()
    endif()
endfunction()
