// Package install は `remoru host install` と実行者側ステップ（docs/design/03_architecture.md「導入」）。
//
// 外の世界（ファイル・環境変数・コマンド・ユーザー情報）は System を通し、テストでは偽物に差し替える。
// 判定と手順の組み立ては副作用のない関数で、Run がそれらを順に呼ぶ。
package install

import (
	"fmt"
	"path/filepath"
	"strings"
)

// Platform は素の Linux・WSL1・WSL2 の別。
type Platform int

const (
	PlatformLinux Platform = iota
	PlatformWSL1
	PlatformWSL2
)

// detectPlatform は素の Linux・WSL1・WSL2 を見分ける。
//   - WSL1 のカーネル文字列は `…-Microsoft`（大文字 M）で `WSL2` を含まない。WSL1 も
//     WSL_DISTRO_NAME と WSLInterop を持つので、/proc/version を先に見る
//   - WSL2 は /proc/sys/fs/binfmt_misc/WSLInterop か WSL_DISTRO_NAME があれば WSL2
func detectPlatform(procVersion string, interopExists bool, distro string) Platform {
	switch {
	case strings.Contains(procVersion, "Microsoft") && !strings.Contains(procVersion, "WSL2"):
		return PlatformWSL1
	case interopExists || distro != "":
		return PlatformWSL2
	}
	return PlatformLinux
}

// systemdRunning は systemd が動いているか。
//   - WSL2 は PID 1 が systemd であることを必須にする。/run/systemd/system だけでは起動途中や
//     残骸のことがあり、systemctl が失敗するため
//   - それ以外は PID 1 が systemd か /run/systemd/system がある（sd_booted と同じ見方）
func systemdRunning(p Platform, pid1Comm string, runSystemdExists bool) bool {
	pid1 := strings.TrimSpace(pid1Comm) == "systemd"
	if p == PlatformWSL2 {
		return pid1
	}
	return runSystemdExists || pid1
}

type envFacts struct {
	platform       Platform
	distro         string
	systemdRunning bool
	isRoot         bool
	sudoUser       string
}

func collectFacts(sys System) envFacts {
	distro := sys.Getenv("WSL_DISTRO_NAME")
	version, _ := sys.ReadFile("/proc/version")
	pid1, _ := sys.ReadFile("/proc/1/comm")
	p := detectPlatform(version, sys.Exists("/proc/sys/fs/binfmt_misc/WSLInterop"), distro)
	return envFacts{
		platform:       p,
		distro:         distro,
		systemdRunning: systemdRunning(p, pid1, sys.Exists("/run/systemd/system")),
		isRoot:         sys.IsRoot(),
		sudoUser:       sys.Getenv("SUDO_USER"),
	}
}

// EnvError は中断する理由。文は直し方まで含む。
type EnvError struct{ msg string }

func (e *EnvError) Error() string { return e.msg }

var (
	errWSL2NoSystemd = &EnvError{"WSL2 で systemd が無効です。/etc/wsl.conf に `[boot]` と `systemd=true` を書き、Windows 側で `wsl --shutdown` を実行してから、WSL を開き直してください"}
	errNoSystemd     = &EnvError{"systemd がありません。systemd のある Linux で動かしてください"}
	errNotRoot       = &EnvError{"権限が足りません。`sudo remoru host install` のように sudo で実行し直してください"}
	errNoSudoUser    = &EnvError{"SUDO_USER がありません（root で直接実行したようです）。ホストを動かす普段使うユーザーから `sudo remoru host install` を実行し直してください"}
)

func errWSL1(distro string) *EnvError {
	if distro == "" {
		distro = "<ディストロ>"
	}
	return &EnvError{fmt.Sprintf("WSL1 では動かせません。PowerShell で `wsl --set-version %s 2` を実行して WSL2 に変えてください", distro)}
}

func errMntPath(flag, path string) *EnvError {
	return &EnvError{fmt.Sprintf("%s が /mnt 配下（%s）です。WSL2 の ext4 上（例: ~/ の下）を指定してください。/mnt は遅く、権限も保てません", flag, path)}
}

// checkEnvironment は設計書「導入」の表の順に調べる。SUDO_USER が無い・root なら実行者を決められない。
func checkEnvironment(f envFacts) error {
	switch {
	case f.platform == PlatformWSL1:
		return errWSL1(f.distro)
	case !f.systemdRunning && f.platform == PlatformWSL2:
		return errWSL2NoSystemd
	case !f.systemdRunning:
		return errNoSystemd
	case !f.isRoot:
		return errNotRoot
	case f.sudoUser == "" || f.sudoUser == "root":
		return errNoSudoUser
	}
	return nil
}

// underMnt は（.. を畳んだ）パスが /mnt かその下か。
func underMnt(path string) bool {
	return isWithin(filepath.Clean(path), "/mnt")
}

// isWithin は path が dir と同じかその下か（名前の前方一致は別とみなす）。
func isWithin(path, dir string) bool {
	rel, err := filepath.Rel(dir, path)
	return err == nil && rel != ".." && !strings.HasPrefix(rel, "../")
}
