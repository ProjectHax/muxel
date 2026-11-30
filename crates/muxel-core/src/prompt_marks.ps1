if ($ExecutionContext.SessionState.LanguageMode -eq 'FullLanguage') {
    & {
        $token = '__MUXEL_PROMPT_TOKEN__'
        $currentPrompt = Get-Item Function:prompt -ErrorAction Ignore
        $original = if ($null -ne $currentPrompt) { $currentPrompt.ScriptBlock }
        $state = @{ Reader = $null }
        $escape = [char]27
        $end = [string]$escape + [char]92
        $commandMark = '{0}]133;C{1}' -f $escape, $end
        $failedStatus = [System.Management.Automation.ErrorRecord]::new(
            [System.Exception]::new('muxel'), 'MuxelPromptStatus', 'NotSpecified', $null)
        $moduleMissing = {
            param($module)
            $null -ne $module -and (Get-Module -All -Name $module.Name) -notcontains $module
        }

        Set-Item Function:global:prompt ({
            [CmdletBinding()]
            param()
            $ok = $?
            $display = 'PS>'
            if ($null -ne $original) {
                if (-not $ok) { Write-Error muxel -ErrorAction Ignore }
                $output = @(& $original)
                # ConsoleHost displays the first base object, without PowerShell formatting.
                if ($output.Count -gt 0 -and $null -ne $output[0]) {
                    $first = $output[0].PSObject.BaseObject
                    if ($first -is [ValueType] -and $first -is [IFormattable]) {
                        $display = $first
                    } else {
                        $text = $first.ToString()
                        if (-not [string]::IsNullOrEmpty($text)) { $display = $text }
                    }
                }
            }

            $busy = $true
            try {
                $read = Get-Item Function:PSConsoleHostReadLine -ErrorAction Ignore
                if ($null -eq $read) {
                    $state.Reader = $null
                } elseif ($null -ne $state.Reader -and [object]::ReferenceEquals($read.ScriptBlock, $state.Reader.Script)) {
                    if (& $moduleMissing $state.Reader.Module) {
                        Remove-Item Function:PSConsoleHostReadLine -ErrorAction Stop
                        $state.Reader = $null
                    }
                } else {
                    $line = $read.ScriptBlock
                    $module = $line.Module
                    # A closure can have a private dynamic module that was never imported.
                    if (& $moduleMissing $module) { $module = $null }
                    $wrapped = @{
                        Module = $module
                        ModuleMissing = $moduleMissing
                        CommandMark = $commandMark
                        Script = $null
                    }
                    # Keep this reader in the closure so a later hook can chain it.
                    $wrapped.Script = {
                        [System.Diagnostics.DebuggerHidden()] param()
                        $readerOk = $?
                        if (& $wrapped.ModuleMissing $wrapped.Module) {
                            $current = Get-Item Function:PSConsoleHostReadLine -ErrorAction Ignore
                            if ($null -ne $current -and [object]::ReferenceEquals($current.ScriptBlock, $wrapped.Script)) {
                                Remove-Item Function:PSConsoleHostReadLine -ErrorAction Stop
                            }
                            # No output tells ConsoleHost to use its own reader.
                            return
                        }
                        if (-not $readerOk) { Write-Error muxel -ErrorAction Ignore }
                        $typed = & $line
                        [Console]::Write($wrapped.CommandMark)
                        $typed
                    }.GetNewClosure()
                    Set-Item Function:global:PSConsoleHostReadLine $wrapped.Script -ErrorAction Stop
                    $state.Reader = $wrapped
                }

                # A failed check leaves the shell busy rather than certifying idle.
                $busy = -not ($NestedPromptLevel -eq 0 -and
                    -not (Get-Job -ErrorAction Stop | Where-Object { $_.State -notin 'Completed', 'Failed', 'Stopped' }) -and
                    -not (Get-EventSubscriber -Force -ErrorAction Stop) -and
                    @(Get-Runspace -ErrorAction Stop).Count -eq 1 -and
                    -not [Console]::KeyAvailable)
            } catch { }

            $mark = if ($busy) { 'busy' } else { 'idle' }
            $format = '{0}]133;A{1}{2}{0}]133;B;muxel={3};{4}{1}'
            $parts = [object[]]@($escape, $end, $display, $mark, $token)
            if ($display -is [IFormattable]) {
                # ConsoleHost formats numbers and dates outside the prompt pipeline,
                # which can have a different culture from the profile's thread.
                [System.Runtime.CompilerServices.FormattableStringFactory]::Create($format, $parts)
            } else {
                $format -f $parts
            }
            if (-not $ok) {
                # Write-Error alone would set status only inside this function.
                $ErrorActionPreference = 'Ignore'
                $PSCmdlet.WriteError($failedStatus)
            }
        }.GetNewClosure())
    }
}
