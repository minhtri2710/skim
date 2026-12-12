import 'dart:io';

void main() {
  final cmd = stdin.readLineSync() ?? '';
  Process.run('sh', ['-c', cmd]);
  Process.run('ls', [cmd]);
  final n = int.parse(cmd);
  Process.run('sh', ['-c', 'kill ' + n.toString()]);
}
