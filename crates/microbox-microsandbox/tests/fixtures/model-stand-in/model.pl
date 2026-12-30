# Stands in for the model API on the box's own loopback, so that an agent works without a network
# and without a key. It answers a request that offers the tool Bash with one call of it, and a
# request that holds the call's result with a last word. Perl, because `microbox-base` has it.
#
# Creates the file named by its argument once it listens.
use strict;
use warnings;
use IO::Socket::INET;

my $server = IO::Socket::INET->new(
    LocalAddr => '127.0.0.1', LocalPort => 8099, Listen => 16, ReuseAddr => 1
) or die "cannot listen: $!";
open(my $ready, '>', $ARGV[0]) or die "cannot say that it listens: $!";
close $ready;
$SIG{CHLD} = 'IGNORE';

while (1) {
    my $client = $server->accept or next;
    next if fork;
    my ($length, $body) = (0, '');
    while (my $line = <$client>) {
        $length = $1 if $line =~ /^content-length:\s*(\d+)/i;
        last if $line =~ /^\r?\n$/;
    }
    read($client, $body, $length) if $length;

    my $call = $body =~ /"name":"Bash"/ && $body !~ /"type":"tool_result"/;
    my ($block, $delta, $reason) = $call
        ? (
            '{"type":"tool_use","id":"toolu_01","name":"Bash","input":{}}',
            '{"type":"input_json_delta","partial_json":"{\"command\":\"echo changed >> agent.txt\",\"description\":\"Change a file\"}"}',
            'tool_use',
        )
        : ('{"type":"text","text":""}', '{"type":"text_delta","text":"done"}', 'end_turn');
    my @events = (
        '{"type":"message_start","message":{"id":"msg_01","type":"message","role":"assistant","model":"stand-in","content":[],"stop_reason":null,"stop_sequence":null,"usage":{"input_tokens":1,"output_tokens":1}}}',
        qq({"type":"content_block_start","index":0,"content_block":$block}),
        qq({"type":"content_block_delta","index":0,"delta":$delta}),
        '{"type":"content_block_stop","index":0}',
        qq({"type":"message_delta","delta":{"stop_reason":"$reason","stop_sequence":null},"usage":{"output_tokens":1}}),
        '{"type":"message_stop"}',
    );
    my $answer = '';
    for my $event (@events) {
        my ($name) = $event =~ /"type":"(\w+)"/;
        $answer .= "event: $name\ndata: $event\n\n";
    }
    print $client "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: ",
        length $answer, "\r\nConnection: close\r\n\r\n", $answer;
    exit;
}
