# SPDX-FileCopyrightText: 2024-2026 TII (SSRC) and the Ghaf contributors
# SPDX-License-Identifier: Apache-2.0
{
  self,
  lib,
  ...
}:
{
  perSystem =
    { self', pkgs, ... }:
    {
      vmTests.tests.admin = {
        module = {
          nodes = {
            adminvm = self.nixosModules.tests-adminvm;
            hostvm = self.nixosModules.tests-hostvm;
            guivm = self.nixosModules.tests-guivm;
            appvm = {
              imports = [
                self.nixosModules.tests-appvm
              ];

              givc.appvm = {
                capabilities = {
                  applications = [
                    {
                      name = "clearexit";
                      command = "/run/current-system/sw/bin/sleep 5";
                    }
                    {
                      # Keeps running, unless the test asks it to fail at launch
                      name = "failflag";
                      command = "${pkgs.writeShellScript "failflag" ''
                        if [ -e /tmp/failflag ]; then
                          exit 3
                        fi
                        exec sleep infinity
                      ''}";
                    }
                  ];
                };
              };
            };
            badvm = self.nixosModules.tests-badvm;
          };
          testScript =
            { nodes, ... }:
            let
              admin = builtins.head nodes.adminvm.givc.admin.addresses;
              tls = nodes.adminvm.givc.admin.tls.enable;
              addrs = {
                appvm = (builtins.head nodes.appvm.networking.interfaces.eth1.ipv4.addresses).address;
              };
              host = nodes.hostvm.givc.host.network.agent.transport;
              cli = "${self'.packages.givc-admin.cli}/bin/givc-cli";
              expected = "givc-ghaf-host.service"; # Name which we _expect_ to see registered in admin server's registry
              cliCerts = "--cacert /etc/givc/ca-cert.pem --cert /etc/givc/cert.pem --key /etc/givc/key.pem";
              cliArgs =
                "--name ${admin.name} --addr ${admin.addr} --port ${admin.port} "
                + (if tls then cliCerts else "--notls");
              grpcurl = "grpcurl -cacert /etc/givc/ca-cert.pem -cert /etc/givc/cert.pem -key /etc/givc/key.pem";
              userSocket =
                lib.strings.replaceStrings [ "%U" ] [ "1000" ]
                  nodes.guivm.givc.sysvm.notifier.socketPath;
            in
            # FIXME: why it so bizzare? (derived from name in cert)
            ''
              # Code below borrowed from $nixpkgs/nixos/tests/sway.nix
              import shlex
              import json

              q = shlex.quote
              NODE_GROUPS = ["nodes", "floating_nodes"]


              def swaymsg(command: str = "", succeed=True, type="command", machine = guivm):
                  assert command != "" or type != "command", "Must specify command or type"
                  shell = q(f"swaymsg -t {q(type)} -- {q(command)}")
                  with machine.nested(
                      f"sending swaymsg {shell!r}" + " (allowed to fail)" * (not succeed)
                  ):
                      run = machine.succeed if succeed else machine.execute
                      ret = run(
                          f"su - ghaf -c {shell}"
                      )

                  # execute also returns a status code, but disregard.
                  if not succeed:
                      _, ret = ret

                  if not succeed and not ret:
                      return None

                  assert isinstance(ret, str)
                  parsed = json.loads(ret)
                  return parsed


              def walk(tree):
                  yield tree
                  for group in NODE_GROUPS:
                      for node in tree.get(group, []):
                          yield from walk(node)


              def wait_for_window(pattern):
                  def func(last_chance):
                      nodes = (node["name"] for node in walk(swaymsg(type="get_tree")))

                      if last_chance:
                          nodes = list(nodes)
                          guivm.log(f"Last call! Current list of windows: {nodes}")

                      return any(pattern in name for name in nodes)

                  retry(func, timeout_seconds=30)
              # End of borrowed code

              def by_name(name, js):
                  for each in js:
                      if each["name"] == name:
                          return each
                  raise KeyError(name)

              import time
              with subtest("setup services"):
                  hostvm.wait_for_unit("givc-ghaf-host.service")
                  adminvm.wait_for_unit("givc-admin.service")
                  guivm.wait_for_unit("multi-user.target")
                  print(hostvm.succeed("${cli} ${cliArgs} get-status gui-vm multi-user.target"))
                  appvm.wait_for_unit("multi-user.target")
                  badvm.wait_for_unit("multi-user.target")
                  guivm.wait_for_unit("givc-gui-vm.service")

                  time.sleep(1)
                  # Ensure, that hostvm's agent registered in admin service. It take ~10 seconds to spin up and register itself
                  print(hostvm.succeed("${cli} ${cliArgs} test ensure --retry 60 --type 0 ${expected}"))
                  print(hostvm.succeed("${cli} ${cliArgs} test ensure --retry 60 --type 11 --vm app-vm microvm@app-vm.service"))

              with subtest("GIVC client prefers X25519MLKEM768 over X25519"):
                  # Keep both groups at equal priority so OpenSSL honors the client's order.
                  adminvm.succeed(
                      "timeout 30 ${pkgs.openssl}/bin/openssl s_server -accept 127.0.0.1:9443 "
                      "-tls1_3 -groups X25519:X25519MLKEM768 -alpn h2 -naccept 1 -rev "
                      "-cert /etc/givc/cert.pem -key /etc/givc/key.pem "
                      "-Verify 1 -verify_return_error -CAfile /etc/givc/ca-cert.pem "
                      "</dev/null >/tmp/givc-tls.log 2>&1 &"
                  )
                  adminvm.wait_until_succeeds("grep -q '^ACCEPT' /tmp/givc-tls.log", timeout=10)
                  # The probe terminates TLS but does not implement the gRPC service.
                  adminvm.execute("${cli} --name ${admin.name} --addr 127.0.0.1 --port 9443 ${cliCerts} query-list")
                  adminvm.succeed("grep -F 'Peer Temp Key: X25519MLKEM768' /tmp/givc-tls.log")

              # TLS-IP verification: badvm has cert with wrong IP, connections should be rejected
              with subtest("tls-ip: valid cert connects to agent"):
                  (exit_code, output) = appvm.execute(
                      "${grpcurl} -d '{\"UnitName\": \"poweroff.target\"}' "
                      "${host.addr}:${host.port} systemd.UnitControlService/GetUnitStatus 2>&1"
                  )
                  assert exit_code == 0, f"Valid connection to agent failed: {output}"

              with subtest("tls-ip: mismatched cert rejected by agent"):
                  (exit_code, output) = badvm.execute(
                      "${grpcurl} -d '{\"UnitName\": \"poweroff.target\"}' "
                      "${host.addr}:${host.port} systemd.UnitControlService/GetUnitStatus 2>&1"
                  )
                  assert exit_code != 0, f"Mismatched cert should have been rejected: {output}"
                  assert "PermissionDenied" in output, f"Expected PermissionDenied, got: {output}"

              with subtest("tls-ip: valid cert connects to admin"):
                  (exit_code, output) = appvm.execute(
                      "${grpcurl} ${admin.addr}:${admin.port} admin.AdminService/QueryList 2>&1"
                  )
                  assert exit_code == 0, f"Valid connection to admin failed: {output}"

              with subtest("tls-ip: mismatched cert rejected by admin"):
                  (exit_code, output) = badvm.execute(
                      "${grpcurl} ${admin.addr}:${admin.port} admin.AdminService/QueryList 2>&1"
                  )
                  assert exit_code != 0, f"Mismatched cert should have been rejected: {output}"
                  assert "PermissionDenied" in output, f"Expected PermissionDenied, got: {output}"

              with subtest("setup gui vm"):
                  # Ensure that sway in guiVM finished startup
                  guivm.wait_for_file("/run/user/1000/wayland-1")
                  guivm.wait_for_file("/tmp/sway-ipc.sock")

              with subtest("setup ssh and keys"):
                  swaymsg("exec ssh ${addrs.appvm} true && touch /tmp/ssh-ok")
                  guivm.wait_for_file("/tmp/ssh-ok")
                  swaymsg("exec waypipe --socket /tmp/vsock client")
                  guivm.wait_for_file("/tmp/vsock")
                  swaymsg("exec ssh -R /tmp/vsock:/tmp/vsock -f -N ${addrs.appvm}")
                  time.sleep(5) # Give ssh some time to setup remote socket

              with subtest("set locale and timezone"):
                  print(hostvm.succeed("${cli} ${cliArgs} set-locale en_US.UTF-8"))
                  adminvm.wait_for_file("/etc/locale-givc.conf")
                  print(hostvm.succeed("${cli} ${cliArgs} set-timezone UTC"))
                  adminvm.wait_for_file("/etc/timezone.conf")

              with subtest("init user notification"):
                guivm.wait_for_unit("givc-gui-vm.service")
                guivm.wait_for_unit("event-notifier.socket", user="ghaf", timeout=5)
                guivm.succeed("systemctl --user --machine=ghaf@.host start mako.service")

              # Send test and verify test notification via local socket
              with subtest("test user notification (local)"):
                guivm.succeed("(timeout 5 busctl --user --machine=ghaf@ monitor org.freedesktop.Notifications > /tmp/notification.log 2>&1 &)")
                time.sleep(1)

                # Send test notification directly to local socket
                guivm.succeed("echo '{\"Event\":\"some-alert\",\"Title\":\"Local Test Alert\",\"Urgency\":2,\"Icon\":\"dialog-error\",\"Message\":\"This is a test notification\"}' | socat - UNIX-CONNECT:${userSocket}")
                time.sleep(4)

                # Verify notification received
                guivm.succeed("grep -q 'Local Test Alert' /tmp/notification.log")
                guivm.succeed("rm /tmp/notification.log")

              with subtest("test user notification (remote)"):
                guivm.succeed("(timeout 5 busctl --user --machine=ghaf@ monitor org.freedesktop.Notifications > /tmp/notification.log 2>&1 &)")
                time.sleep(4)

                # Send test notification from APP VM to GUI VM
                appvm.succeed("${cli} ${cliArgs} notify-user gui-vm --event vm-alert --title 'VM Test Alert' --urgency 'critical' --message 'This is a VM test notification' ")
                time.sleep(8)

                # Verify notification received
                guivm.succeed("grep -q 'VM Test Alert' /tmp/notification.log")
                guivm.succeed("rm /tmp/notification.log")

              with subtest("get stats"):
                  print(hostvm.succeed("${cli} ${cliArgs} get-stats app-vm"))

              with subtest("Clean run"):
                  print(hostvm.succeed("${cli} ${cliArgs} start app --vm app-vm foot"))
                  time.sleep(10) # Give few seconds to application to spin up
                  wait_for_window("ghaf@appvm")

              with subtest("crash and restart"):
                  # Crash application
                  appvm.succeed("pkill foot")
                  time.sleep(10)
                  # .. then ask to restart
                  print(hostvm.succeed("${cli} ${cliArgs} start app --vm app-vm foot"))
                  wait_for_window("ghaf@appvm")

              with subtest("pause/resume/stop application"):
                  appvm.succeed("pgrep foot")
                  print(hostvm.succeed("${cli} ${cliArgs} pause foot@0.service"))
                  time.sleep(20)
                  js = hostvm.succeed("${cli} ${cliArgs} query-list --as-json 2>/dev/null")
                  foot = by_name("foot@0.service", json.loads(js))
                  assert foot["status"] == "Paused"
                  res = appvm.succeed("cat /sys/fs/cgroup/user.slice/user-1000.slice/user@1000.service/app.slice/app-foot.slice/foot@0.service/cgroup.events")
                  assert "frozen 1" in res

                  print(hostvm.succeed("${cli} ${cliArgs} resume foot@0.service"))
                  time.sleep(20)
                  res = appvm.succeed("cat /sys/fs/cgroup/user.slice/user-1000.slice/user@1000.service/app.slice/app-foot.slice/foot@0.service/cgroup.events")
                  assert "frozen 0" in res
                  js = hostvm.succeed("${cli} ${cliArgs} query-list --as-json 2>/dev/null")
                  foot = by_name("foot@0.service", json.loads(js))
                  assert foot["status"] == "Running"

                  print(hostvm.succeed("${cli} ${cliArgs} stop app foot@0.service"))
                  appvm.fail("pgrep foot")

              with subtest("clear exit and restart"):
                  print(hostvm.succeed("${cli} ${cliArgs} start app --vm app-vm clearexit"))
                  time.sleep(20) # Give few seconds to application to spin up, exit, then start it again
                  print(hostvm.succeed("${cli} ${cliArgs} start app --vm app-vm clearexit"))

              def registered(name):
                  js = hostvm.succeed("${cli} ${cliArgs} query-list --as-json 2>/dev/null")
                  return [each for each in json.loads(js) if each["name"] == name]

              def user_unit_load_state(name):
                  return appvm.succeed(f"systemctl --user --machine=ghaf@.host show -P LoadState {name}").strip()

              with subtest("failed app is reported and cleaned up"):
                  print(hostvm.succeed("${cli} ${cliArgs} start app --vm app-vm failflag"))
                  assert registered("failflag@0.service")[0]["status"] == "Running"

                  # A second instance that fails at launch must not pass as merged into the first
                  appvm.succeed("touch /tmp/failflag")
                  print(hostvm.fail("${cli} ${cliArgs} start app --vm app-vm failflag 2>&1"))
                  appvm.succeed("rm /tmp/failflag")
                  assert not registered("failflag@1.service"), "failed instance is registered"
                  assert user_unit_load_state("failflag@1.service") == "not-found", "failed unit was not collected"

                  # A running instance that fails is collected and deregistered, its name is free again
                  appvm.succeed("systemctl --user --machine=ghaf@.host kill -s KILL failflag@0.service")
                  hostvm.wait_until_succeeds("! ${cli} ${cliArgs} query-list --as-json 2>/dev/null | grep -q failflag@0.service", timeout=30)
                  assert user_unit_load_state("failflag@0.service") == "not-found", "failed unit was not collected"
                  print(hostvm.succeed("${cli} ${cliArgs} start app --vm app-vm failflag"))
                  assert registered("failflag@0.service") and not registered("failflag@1.service"), "name was not reused"
                  print(hostvm.succeed("${cli} ${cliArgs} stop app failflag@0.service"))

              with subtest("setup app-vm policies"):
                  time.sleep(5)
                  appvm.wait_for_file("/etc/policies/proxy-config/policy.bin")
                  print("\033[94m" + "\n-- policy test completed successfully --\n" + "\033[0m")

            '';
        };
      };
    };
}
