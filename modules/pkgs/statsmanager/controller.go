// SPDX-FileCopyrightText: 2024-2026 TII (SSRC) and the Ghaf contributors
// SPDX-License-Identifier: Apache-2.0
package statsmanager

import (
	"bufio"
	"cmp"
	"context"
	"fmt"
	"iter"
	"os"
	"os/exec"
	"path/filepath"
	"slices"
	"strconv"
	"strings"
	"sync"
	"time"

	stats_api "givc/modules/api/stats"
)

type StatPidFields int

const (
	ProcParentPid StatPidFields = iota
	ProcProcessGroup
	ProcSessionId
	ProcTtyNumber
	ProcTtyProcGroup
	ProcFlags
	ProcMinorFaults
	ProcChildMinorFaults
	ProcMajorFaults
	ProcChildMajorFaults
	ProcUserTime
	ProcSysTime
	ProcChildUserTime
	ProcChildSysTime
	ProcPriority
	ProcNice
	ProcNumThreads
	ProcJiffiesToAlrm
	ProcStartTime
	ProcVmSize
	ProcResidentSetSize
)

type StatFields int

const (
	SysUserTime StatFields = iota
	SysNiceTime
	SysSystemTime
	SysIdleTime
	SysIoWaitTime
	SysIrq
	SysSoftIrq
	SysSteal
	SysGuest
	SysGuestNice
)

type process struct {
	name   string
	state  string
	values []uint64
}

type StatsController struct {
	mu                 sync.Mutex
	jiffies            uint64
	processes          map[uint64]process
	totals             []uint64
	networkInterface   string
	networkReceived    uint64
	networkTransmitted uint64
	networkSampleTime  time.Time
}

func NewController() (*StatsController, error) {
	return &StatsController{
		processes:        make(map[uint64]process),
		totals:           make([]uint64, SysGuestNice+1),
		networkInterface: os.Getenv("GIVC_INTERNAL_INTERFACE"),
	}, nil
}

// GetMemoryStats retrieves memory statistics from the system.
func (c *StatsController) GetMemoryStats(ctx context.Context) (*stats_api.MemoryStats, error) {

	// Input validation
	if ctx == nil {
		return nil, fmt.Errorf("context cannot be nil")
	}

	file, err := os.Open("/proc/meminfo")

	if err != nil {
		return nil, fmt.Errorf("Could not open memory info")
	}

	lines := bufio.NewScanner(file)
	fields := make(map[string]uint64)

	for lines.Scan() {
		items := strings.FieldsSeq(lines.Text())
		next, stop := iter.Pull(items)
		defer stop()
		key, ok := next()
		if !ok {
			return nil, fmt.Errorf("Unsupported statistics format")
		}
		value, ok := next()
		if !ok {
			return nil, fmt.Errorf("Unsupported statistics format")
		}
		val, err := strconv.ParseUint(value, 10, 64)
		if err != nil {
			return nil, fmt.Errorf("Unsupported statistics format")
		}
		fields[key] = val
	}

	return &stats_api.MemoryStats{
		Total:     fields["MemTotal:"] * 1024,
		Free:      fields["MemFree:"] * 1024,
		Available: fields["MemAvailable:"] * 1024,
		Cached:    fields["Cached:"] * 1024,
	}, nil
}

// GetLoadStats retrieves load statistics from the system.
func (c *StatsController) GetLoadStats(ctx context.Context) (*stats_api.LoadStats, error) {

	// Input validation
	if ctx == nil {
		return nil, fmt.Errorf("context cannot be nil")
	}

	loads, err := os.ReadFile("/proc/loadavg")

	if err != nil {
		return nil, fmt.Errorf("Could not open load info")
	}

	items := strings.Fields(string(loads))

	if len(items) < 3 {
		return nil, fmt.Errorf("Could not parse load info")
	}

	load := make([]float32, 3)
	for i := 0; i < 3; i++ {
		val, err := strconv.ParseFloat(items[i], 32)
		if err != nil {
			return nil, fmt.Errorf("Could not parse load info")
		}
		load[i] = float32(val)
	}

	return &stats_api.LoadStats{
		Load1Min:  load[0],
		Load5Min:  load[1],
		Load15Min: load[2],
	}, nil
}

// GetProcessStats retrieves process statistics from the system.
func (c *StatsController) GetProcessStats(ctx context.Context) (*stats_api.ProcessStats, error) {
	// Input validation
	if ctx == nil {
		return nil, fmt.Errorf("context cannot be nil")
	}

	// Mutex lock to ensure thread safety
	c.mu.Lock()
	defer c.mu.Unlock()

	file, err := os.Open("/proc/stat")
	if err != nil {
		return nil, fmt.Errorf("failed to read stats")
	}

	lines := bufio.NewScanner(file)

	if !lines.Scan() {
		return nil, fmt.Errorf("failed to read stats")
	}

	_, values, found := strings.Cut(lines.Text(), " ")
	if !found {
		return nil, fmt.Errorf("failed to read stats")
	}

	var jiffies uint64
	totals := make([]uint64, SysGuestNice+1)
	i := SysUserTime

	for field := range strings.FieldsSeq(values) {
		jif, err := strconv.ParseUint(field, 10, 64)
		if err != nil {
			return nil, fmt.Errorf("failed to read stats")
		}
		// guest and guest_nice are already included in user and nice
		if i < SysGuest {
			jiffies += jif
		}
		totals[i] = jif
		i++
		if i > SysGuestNice {
			break
		}
	}

	procs, err := os.ReadDir("/proc")
	if err != nil {
		return nil, fmt.Errorf("failed to enumerate processes")
	}

	lastprocesses := c.processes
	c.processes = make(map[uint64]process)
	var changes []process

outer:
	for _, entry := range procs {
		pids := entry.Name()
		pid, err := strconv.ParseUint(pids, 10, 64)

		if err != nil {
			continue
		}

		stat, err := os.ReadFile(fmt.Sprintf("/proc/%s/stat", pids))

		if err != nil {
			continue
		}

		_, namerest, found := strings.Cut(string(stat), "(")
		if !found {
			continue
		}

		name, staterest, found := strings.Cut(namerest, ") ")
		if !found {
			continue
		}

		state, rest, found := strings.Cut(staterest, " ")
		intfields := make([]uint64, ProcResidentSetSize+1)
		i := ProcParentPid
		for field := range strings.FieldsSeq(rest) {
			// TtyProcGroup and Priorty can be negative; not used so just skip
			if i != ProcTtyProcGroup && i != ProcPriority {
				val, err := strconv.ParseUint(field, 10, 64)
				if err != nil {
					continue outer
				}
				intfields[i] = val
			}
			i++
			if i == ProcResidentSetSize+1 {
				break
			}
		}

		if i <= ProcResidentSetSize {
			continue
		}

		prev, found := lastprocesses[pid]
		if found {
			var delta []uint64
			delta = append(delta, intfields...)
			for i := ProcUserTime; i <= ProcChildSysTime; i += 1 {
				delta[i] -= prev.values[i]
			}
			changes = append(changes, process{name, state, delta})
		}

		c.processes[pid] = process{name, state, intfields}
	}

	slices.SortFunc(changes, func(a, b process) int {
		return cmp.Compare(b.values[ProcUserTime]+b.values[ProcSysTime], a.values[ProcUserTime]+a.values[ProcSysTime])
	})

	djiffies := jiffies - c.jiffies
	c.jiffies = jiffies

	usercycles := totals[SysUserTime] - c.totals[SysUserTime]
	syscycles := totals[SysSystemTime] - c.totals[SysSystemTime]
	c.totals = totals

	var cpuProcs []*stats_api.ProcessStat
	for _, proc := range changes[:min(5, len(changes))] {
		userPct := float32(proc.values[ProcUserTime]) * 100 / float32(djiffies)
		sysPct := float32(proc.values[ProcSysTime]) * 100 / float32(djiffies)
		cpuProcs = append(cpuProcs, &stats_api.ProcessStat{Name: proc.name, User: userPct, Sys: sysPct, ResSetSize: proc.values[ProcResidentSetSize]})
	}

	slices.SortFunc(changes, func(a, b process) int {
		return cmp.Compare(b.values[ProcResidentSetSize], a.values[ProcResidentSetSize])
	})

	var memProcs []*stats_api.ProcessStat
	for _, proc := range changes[:min(5, len(changes))] {
		userPct := float32(proc.values[ProcUserTime]) * 100 / float32(djiffies)
		sysPct := float32(proc.values[ProcSysTime]) * 100 / float32(djiffies)
		memProcs = append(memProcs, &stats_api.ProcessStat{Name: proc.name, User: userPct, Sys: sysPct, ResSetSize: proc.values[ProcResidentSetSize]})
	}

	return &stats_api.ProcessStats{CpuProcesses: cpuProcs, MemProcesses: memProcs, UserCycles: usercycles, SysCycles: syscycles, TotalCycles: djiffies, Total: 0, Running: 0}, nil
}

// GetNetworkStats returns bytes transferred since the previous sample of the
// interface configured by GIVC_INTERNAL_INTERFACE, or nil if it is unset.
func (c *StatsController) GetNetworkStats(ctx context.Context) (*stats_api.NetworkStats, error) {
	if ctx == nil {
		return nil, fmt.Errorf("context cannot be nil")
	}
	if c.networkInterface == "" {
		return nil, nil
	}

	c.mu.Lock()
	defer c.mu.Unlock()

	readCounter := func(name string) (uint64, error) {
		data, err := os.ReadFile(filepath.Join("/sys/class/net", c.networkInterface, "statistics", name))
		if err != nil {
			return 0, fmt.Errorf("read %s for %s: %w", name, c.networkInterface, err)
		}
		value, err := strconv.ParseUint(strings.TrimSpace(string(data)), 10, 64)
		if err != nil {
			return 0, fmt.Errorf("parse %s for %s: %w", name, c.networkInterface, err)
		}
		return value, nil
	}
	received, err := readCounter("rx_bytes")
	if err != nil {
		return nil, err
	}
	transmitted, err := readCounter("tx_bytes")
	if err != nil {
		return nil, err
	}
	return c.networkDelta(received, transmitted, time.Now()), nil
}

// networkDelta updates the baseline. The caller holds mu.
func (c *StatsController) networkDelta(received, transmitted uint64, sampledAt time.Time) *stats_api.NetworkStats {
	var receivedBytes, transmittedBytes, intervalNanoseconds uint64
	if !c.networkSampleTime.IsZero() {
		if interval := sampledAt.Sub(c.networkSampleTime); interval > 0 {
			intervalNanoseconds = uint64(interval.Nanoseconds())
		}
		if received >= c.networkReceived {
			receivedBytes = received - c.networkReceived
		}
		if transmitted >= c.networkTransmitted {
			transmittedBytes = transmitted - c.networkTransmitted
		}
	}
	c.networkReceived = received
	c.networkTransmitted = transmitted
	c.networkSampleTime = sampledAt
	return &stats_api.NetworkStats{
		ReceivedBytes:       receivedBytes,
		TransmittedBytes:    transmittedBytes,
		IntervalNanoseconds: intervalNanoseconds,
	}
}

// GetSysinfo retrieves host sysinfo in typed form.
func (c *StatsController) GetSysinfo(ctx context.Context) (*stats_api.SysinfoResponse, error) {
	// Input validation
	if ctx == nil {
		return nil, fmt.Errorf("context cannot be nil")
	}

	return &stats_api.SysinfoResponse{
		GhafVersion:   detectGhafVersion(),
		SecureBoot:    detectSecureBoot(),
		DiskEncrypted: detectDiskEncryption(),
	}, nil
}

func runSystemCommandOutput(name string, args ...string) ([]byte, error) {
	if path, err := exec.LookPath(name); err == nil {
		return exec.Command(path, args...).Output()
	}
	return nil, fmt.Errorf("binary %q not found in PATH", name)
}

func detectGhafVersion() string {
	if out, err := runSystemCommandOutput("ghaf-version"); err == nil {
		if version := strings.TrimSpace(string(out)); version != "" {
			return version
		}
	}
	return "Unknown"
}

func detectSecureBoot() *bool {
	// Use bootctl output only (no direct /sys access).
	if out, err := runSystemCommandOutput("bootctl", "status"); err == nil {
		for line := range strings.Lines(string(out)) {
			line = strings.TrimSpace(line)
			key, value, found := strings.Cut(line, ":")
			if !found || !strings.EqualFold(strings.TrimSpace(key), "Secure Boot") {
				continue
			}
			valueLower := strings.ToLower(strings.TrimSpace(value))
			if strings.Contains(valueLower, "enable") {
				b := true
				return &b
			} else if strings.Contains(valueLower, "disable") {
				b := false
				return &b
			}
		}
	}
	return nil
}

func detectDiskEncryption() *bool {
	// Use lsblk output: if any device has TYPE=crypt, encryption is active.
	out, err := runSystemCommandOutput("lsblk", "-rno", "TYPE")
	if err != nil {
		return nil
	}

	for line := range strings.Lines(string(out)) {
		if strings.EqualFold(strings.TrimSpace(line), "crypt") {
			v := true
			return &v
		}
	}
	v := false
	return &v
}
