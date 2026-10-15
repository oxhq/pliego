<?php

/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

declare(strict_types=1);
// External real-native admission controls. No SDK source mutation, HTML rendering,
// successful-job reuse, native builds or timing/corpus benchmark claims.
use Pliego\Php\Internal\Api2InputJob;
use Pliego\Php\Internal\CanonicalJson;
if ($argc !== 9) { fwrite(STDERR,"usage: php native-image-corruption.php AUTOLOAD SOURCE_DELIVERY NATIVE SHA256 FRESH_EVIDENCE PAGES ALTERNATE_PNG FIXTURE_MANIFEST\n"); exit(64); }
require $argv[1];
$autoload=realpath($argv[1]);
function need(bool $condition,string $reason): void { if (!$condition) throw new RuntimeException($reason); }
function descriptor(string $path): array { return ['path'=>realpath($path),'bytes'=>filesize($path),'sha256'=>'sha256:'.hash_file('sha256',$path)]; }
function put(string $path,string $bytes): void { need(file_put_contents($path,$bytes)===strlen($bytes),'short write: '.$path); }
function mutate(string $path): void { $bytes=file_get_contents($path); need(is_string($bytes)&&strlen($bytes)>0,'mutation source missing'); $at=intdiv(strlen($bytes),2); $bytes[$at]=chr(ord($bytes[$at])^1); put($path,$bytes); }
/** Preserve PNG framing/IHDR while making IDAT zlib decompression invalid. */
function corruptIDAT(string $png): string
{
    need(str_starts_with($png,"\x89PNG\r\n\x1a\n"),'PNG signature required');
    $offset=8;
    while ($offset+12<=strlen($png)) {
        $length=unpack('Nlength',substr($png,$offset,4))['length'];
        need($length<=strlen($png)-$offset-12,'PNG chunk exceeds input');
        $type=substr($png,$offset+4,4);
        if ($type==='IDAT') {
            need($length>=2,'PNG fixture requires zlib header');
            $payload=substr($png,$offset+8,$length);
            // CMF=0 declares an invalid compression method. Recompute the PNG
            // chunk CRC so admission reaches zlib decoding, not framing checks.
            $payload[0]="\x00";
            $chunk=$type.$payload;
            return substr($png,0,$offset+4).$chunk.hash('crc32b',$chunk,true).substr($png,$offset+12+$length);
        }
        $offset+=12+$length;
    }
    throw new RuntimeException('PNG fixture has no IDAT chunk');
}
/** Snapshot only the exact bounded bundle closure into a new protected job. */
function stage(string $source, string $job, int $pages): void
{
    $manifestBytes=file_get_contents($source.'/bundle.json');
    need(is_string($manifestBytes)&&strlen($manifestBytes)<=1048576,'source bundle size');
    $manifest=CanonicalJson::decodeFrame($manifestBytes,'control source bundle');
    need(($manifest['schema']??null)==='pliego.bundle-manifest'&&($manifest['version']??null)===1,'source bundle contract');
    $snapshot=['bundle.json'=>$manifestBytes]; $total=strlen($manifestBytes); $previous='';
    foreach($manifest['entries'] as $entry) {
        $relative=$entry['path'];
        need(is_string($relative)&&$relative>$previous&&preg_match('~^(document\.pdf|scene\.json|resources/[0-9a-f]{64})$~D',$relative)===1,'unsafe source closure path'); $previous=$relative;
        need(is_int($entry['bytes'])&&$entry['bytes']>0,'invalid source length'); $total+=$entry['bytes']; need($total<=134217728,'source closure budget');
        $path=$source.'/'.$relative; clearstatcache(true,$path); $stats=lstat($path);
        need($stats!==false&&($stats['mode']&0170000)===0100000&&$stats['nlink']===1&&!is_link($path),'source file must be single-link regular');
        $stream=fopen($path,'rb'); need(is_resource($stream),'source open failed');
        try {
            $opened=fstat($stream); need($opened['size']===$entry['bytes']&&$opened['nlink']===1,'source handle identity');
            $bytes=stream_get_contents($stream,$entry['bytes']+1);
        } finally { fclose($stream); }
        need(strlen($bytes)===$entry['bytes']&&'sha256:'.hash('sha256',$bytes)===$entry['sha256'],'source content identity'); $snapshot[$relative]=$bytes;
    }
    $scene=CanonicalJson::decodeFrame($snapshot['scene.json'],'source scene'); need(count($scene['pages'])===$pages,'source page count');
    need(!file_exists($job),'fresh job required'); Api2InputJob::createPrivateRuntimeRoot($job); Api2InputJob::createPrivateRuntimeRoot($job.'/input');
    foreach($snapshot as $relative=>$bytes) {
        $path=$job.'/input/'.$relative;
        if(!is_dir(dirname($path))) Api2InputJob::createPrivateRuntimeRoot(dirname($path));
        $stream=fopen($path,'xb'); need(is_resource($stream),'exclusive stage write');
        try { need(fwrite($stream,$bytes)===strlen($bytes),'short stage write'); } finally { fclose($stream); }
    }
    put($job.'.request.json',json_encode(['bundle_sha256'=>'sha256:'.hash('sha256',$manifestBytes),'schema'=>'pliego.preview-request','version'=>1],JSON_UNESCAPED_SLASHES|JSON_THROW_ON_ERROR));
}
function rebindImage(string $job,array $manifest,array $scene,string $oldAddress,string $newBytes,string $requestPath): void {
    $newAddress='sha256:'.hash('sha256',$newBytes); $oldPath='resources/'.substr($oldAddress,7); $newPath='resources/'.substr($newAddress,7);
    need($oldPath!==$newPath,'replacement must change image identity');
    foreach ($scene['pages'] as &$page) foreach ($page['operations'] as &$operation) if (($operation['type']??null)==='image' && $operation['resource']===$oldAddress) $operation['resource']=$newAddress;
    unset($page,$operation);
    $sceneBytes=CanonicalJson::encodeFrame($scene,'rebound scene'); put($job.'/input/scene.json',$sceneBytes);
    $targetExists=false;
    foreach ($manifest['entries'] as $entry) if ($entry['path']===$newPath) {
        need(!$targetExists && $entry['sha256']===$newAddress && $entry['bytes']===strlen($newBytes) && $entry['media_type']==='image/png','existing replacement resource descriptor mismatch');
        need(file_get_contents($job.'/input/'.$newPath)===$newBytes,'existing replacement resource bytes mismatch'); $targetExists=true;
    }
    $entries=[];
    foreach ($manifest['entries'] as $entry) {
        if ($entry['path']===$oldPath && $targetExists) continue;
        if ($entry['path']===$oldPath) { $entry['path']=$newPath; $entry['sha256']=$newAddress; $entry['bytes']=strlen($newBytes); }
        elseif ($entry['path']==='scene.json') { $entry['sha256']='sha256:'.hash('sha256',$sceneBytes); $entry['bytes']=strlen($sceneBytes); }
        $entries[]=$entry;
    }
    $manifest['entries']=$entries; usort($manifest['entries'],static fn(array $a,array $b):int=>strcmp($a['path'],$b['path']));
    unlink($job.'/input/'.$oldPath); if (!$targetExists) put($job.'/input/'.$newPath,$newBytes);
    $bundleBytes=CanonicalJson::encodeFrame($manifest,'rebound bundle'); put($job.'/input/bundle.json',$bundleBytes);
    put($requestPath,json_encode(['bundle_sha256'=>'sha256:'.hash('sha256',$bundleBytes),'schema'=>'pliego.preview-request','version'=>1],JSON_UNESCAPED_SLASHES|JSON_THROW_ON_ERROR));
}
function rebindScene(string $job,array $manifest,array $scene,string $requestPath): void {
    $used=[];
    $walk=function(array $node) use (&$walk,&$used): void { foreach($node as $key=>$value) { if ($key==='resource'&&is_string($value)) $used[$value]=true; elseif(is_array($value)) $walk($value); } }; $walk($scene);
    $sceneBytes=CanonicalJson::encodeFrame($scene,'negative-control scene'); put($job.'/input/scene.json',$sceneBytes);
    $kept=[];
    foreach($manifest['entries'] as $entry) {
        if (str_starts_with($entry['path'],'resources/')&&!isset($used[$entry['sha256']])) { unlink($job.'/input/'.$entry['path']); continue; }
        if ($entry['path']==='scene.json') { $entry['bytes']=strlen($sceneBytes); $entry['sha256']='sha256:'.hash('sha256',$sceneBytes); }
        $kept[]=$entry;
    }
    $manifest['entries']=$kept; $bytes=CanonicalJson::encodeFrame($manifest,'negative-control bundle'); put($job.'/input/bundle.json',$bytes);
    put($requestPath,json_encode(['bundle_sha256'=>'sha256:'.hash('sha256',$bytes),'schema'=>'pliego.preview-request','version'=>1],JSON_UNESCAPED_SLASHES|JSON_THROW_ON_ERROR));
}
function execute(array $command,string $cwd,string $input,string $prefix,int $deadline=30): array {
    $process=proc_open($command,[0=>['file',$input,'r'],1=>['file',$prefix.'.stdout','w'],2=>['file',$prefix.'.stderr','w']],$pipes,$cwd);
    need(is_resource($process),'cannot start process'); $start=hrtime(true); $killed=false;
    try {
        while (true) {
            $status=proc_get_status($process);
            if (!$status['running']) { $exit=$status['exitcode']; break; }
            clearstatcache();
            if ((hrtime(true)-$start)/1e9>$deadline || filesize($prefix.'.stdout')>1048576 || filesize($prefix.'.stderr')>65536) {
                proc_terminate($process,9); $killed=true; $exit=-1; break;
            }
            usleep(10000);
        }
    } finally { $closed=proc_close($process); }
    if ($exit<0 && !$killed) $exit=$closed;
    $record=['command'=>$command,'cwd'=>$cwd,'exit'=>$exit,'killed_by_watchdog'=>$killed,'wall_seconds'=>(hrtime(true)-$start)/1e9,'stdout'=>descriptor($prefix.'.stdout'),'stderr'=>descriptor($prefix.'.stderr')];
    put($prefix.'.process.json',json_encode($record,JSON_PRETTY_PRINT|JSON_UNESCAPED_SLASHES|JSON_THROW_ON_ERROR)."\n");
    need(!$killed,'process exceeded independent host watchdog/transport bound');
    return $record;
}
$source=realpath($argv[2]); $native=realpath($argv[3]); $expected=strtolower(str_replace('sha256:','',$argv[4])); $root=$argv[5]; $pages=(int)$argv[6];
need(is_string($source)&&is_dir($source)&&is_string($native)&&is_file($native),'source/native missing');
need(hash_file('sha256',$native)===$expected,'native does not match authorized final hash');
need(!file_exists($root)&&is_dir(dirname($root)),'fresh evidence root required'); mkdir($root,0700);
$alternate=realpath($argv[7]); need(is_string($alternate)&&is_file($alternate),'alternate PNG required'); $alternateBytes=file_get_contents($alternate); $alternateSize=getimagesizefromstring($alternateBytes); need($alternateSize!==false&&$alternateSize[2]===IMAGETYPE_PNG,'alternate asset must be a valid PNG');
$fixture=json_decode(file_get_contents($argv[8]),true,flags:JSON_THROW_ON_ERROR); $alphaAddress=null;
foreach($fixture['assets'] as $asset) if($asset['name']==='alpha.png') $alphaAddress=$asset['sha256'];
need(is_string($alphaAddress),'fixture must identify alpha.png');
$report=['schema'=>'pliego.native-image-controls','version'=>1,'status'=>'running','started_utc'=>gmdate(DATE_ATOM),'native'=>descriptor($native),'autoload'=>descriptor($argv[1]),'harness'=>descriptor(__FILE__),'source_bundle'=>descriptor($source.'/bundle.json'),'alternate_png'=>descriptor($alternate),'cases'=>[],
    'limits'=>['Admission and unchanged-source proof only, not pixel fidelity, performance, deadline or cancellation qualification.','A self-consistent alternate image is a valid new scene; rejection by independent authored-asset oracle remains required.','Different PNG hashes prove different raster bytes only; independent decoded-pixel comparison is separate.','Native errors use bounded PREVIEW_ERROR stderr, not a success JSON receipt.']];
$sourceInventory=[];
foreach (new RecursiveIteratorIterator(new RecursiveDirectoryIterator($source,FilesystemIterator::SKIP_DOTS)) as $file) {
    if ($file->isFile()) $sourceInventory[$file->getPathname()]=descriptor($file->getPathname());
}
try {
    foreach (['valid','missing-image','alternate-png-original-binding','same-size-image-corruption','malformed-png-consistent-binding','alternate-png-consistent-binding','image-omitted','image-x-plus60','image-width-plus60','alpha-before-backing'] as $case) {
        need(hash_file('sha256',$native)===$expected,'native changed during controls');
        $job=$root.'/'.$case; $empty=$root.'/'.$case.'.empty'; put($empty,'');
        stage($source,$job,$pages);
        $requestPath=$job.'.request.json'; $request=json_decode(file_get_contents($requestPath),true,flags:JSON_THROW_ON_ERROR);
        $manifest=json_decode(file_get_contents($job.'/input/bundle.json'),true,flags:JSON_THROW_ON_ERROR);
        $scene=json_decode(file_get_contents($job.'/input/scene.json'),true,flags:JSON_THROW_ON_ERROR);
        $imageAddresses=[];
        foreach ($scene['pages'] as $page) foreach ($page['operations'] as $operation) if (($operation['type']??null)==='image') { need($operation['media_type']==='image/png','image fixture must use PNG'); $imageAddresses[$operation['resource']]=true; }
        need(count($imageAddresses)>=1,'fixture requires PNG resources'); $imageAddress=array_key_first($imageAddresses); $imagePath='resources/'.substr($imageAddress,7);
        $firstImage=null; $alphaImage=null;
        foreach($scene['pages'][0]['operations'] as $index=>$operation) if(($operation['type']??null)==='image') { if($firstImage===null) $firstImage=$index; if($operation['resource']===$alphaAddress) $alphaImage=$index; }
        need(is_int($firstImage),'first-page visible image required');
        need(hash('sha256',$alternateBytes)!==substr($imageAddress,7),'alternate PNG must differ from authored image');
        switch ($case) {
            case 'missing-image': unlink($job.'/input/'.$imagePath); break;
            case 'alternate-png-original-binding': put($job.'/input/'.$imagePath,$alternateBytes); break;
            case 'same-size-image-corruption': mutate($job.'/input/'.$imagePath); break;
            case 'malformed-png-consistent-binding': rebindImage($job,$manifest,$scene,$imageAddress,corruptIDAT(file_get_contents($job.'/input/'.$imagePath)),$requestPath); break;
            case 'alternate-png-consistent-binding': rebindImage($job,$manifest,$scene,$imageAddress,$alternateBytes,$requestPath); break;
            case 'image-omitted': array_splice($scene['pages'][0]['operations'],$firstImage,1); rebindScene($job,$manifest,$scene,$requestPath); break;
            case 'image-x-plus60': $scene['pages'][0]['operations'][$firstImage]['bounds']['x']+=60; rebindScene($job,$manifest,$scene,$requestPath); break;
            case 'image-width-plus60': $scene['pages'][0]['operations'][$firstImage]['bounds']['width']+=60; rebindScene($job,$manifest,$scene,$requestPath); break;
            case 'alpha-before-backing':
                need(is_int($alphaImage),'alpha placement required'); $backing=null; $alphaBounds=$scene['pages'][0]['operations'][$alphaImage]['bounds'];
                foreach($scene['pages'][0]['operations'] as $index=>$operation) {
                    if($index>=$alphaImage) break;
                    $b=$operation['bounds']??null;
                    if(($operation['type']??null)==='path'&&is_array($b)&&$b['x']<=$alphaBounds['x']&&$b['y']<=$alphaBounds['y']&&$b['x']+$b['width']>=$alphaBounds['x']+$alphaBounds['width']&&$b['y']+$b['height']>=$alphaBounds['y']+$alphaBounds['height']) $backing=$index;
                }
                need(is_int($backing),'covering backing path required'); $moving=$scene['pages'][0]['operations'][$alphaImage]; array_splice($scene['pages'][0]['operations'],$alphaImage,1); array_splice($scene['pages'][0]['operations'],$backing,0,[$moving]); rebindScene($job,$manifest,$scene,$requestPath); break;
        }
        $run=execute([$native,'preview-api2'],$job,$requestPath,$root.'/'.$case.'.native');
        $stdout=file_get_contents($root.'/'.$case.'.native.stdout'); $stderr=file_get_contents($root.'/'.$case.'.native.stderr');
        $outputs=[];
        if (is_dir($job.'/output')) foreach (new RecursiveIteratorIterator(new RecursiveDirectoryIterator($job.'/output',FilesystemIterator::SKIP_DOTS)) as $file) if ($file->isFile()) $outputs[]=descriptor($file->getPathname());
        $sceneMutants=['alternate-png-consistent-binding','image-omitted','image-x-plus60','image-width-plus60','alpha-before-backing'];
        if ($case==='valid' || in_array($case,$sceneMutants,true)) {
            need($run['exit']===0&&$stderr==='','baseline native replay failed');
            $receipt=CanonicalJson::decodeFrame($stdout,'native baseline receipt');
            need(($receipt['schema']??null)==='pliego.preview-result'&&count($receipt['pages']??[])===$pages&&count($outputs)===$pages,'valid image document did not publish expected pages');
            if (in_array($case,$sceneMutants,true)) {
                need(array_column($outputs,'sha256')!==array_column($report['cases']['valid']['outputs'],'sha256'),'alternate PNG did not change raster output bytes');
                $report['alternate_asset_oracle_status']='pending-independent-authored-asset-pixel-check';
            }
        } else {
            need($run['exit']!==0&&$stdout==='','negative returned success or stdout receipt');
            need(strlen($stderr)>0&&strlen($stderr)<=65536&&str_starts_with($stderr,'pliego: PREVIEW_ERROR:'),'negative lacks bounded native error diagnostic');
            need(!file_exists($job.'/output'),'negative published an output directory');
        }
        need(hash_file('sha256',$job.'/input/document.pdf')===substr($sourceInventory[$source.DIRECTORY_SEPARATOR.'document.pdf']['sha256'],7),'negative-control PDF changed');
        $report['cases'][$case]=['status'=>'passed','classification'=>in_array($case,$sceneMutants,true)?'native-success-negative-control-scene-original-pdf-retained-not-a-new-pdf-generation':'admission-control','independent_oracle'=>in_array($case,$sceneMutants,true)?'must-reject-pending':'not-scored-here','process'=>$run,'outputs'=>$outputs,'request'=>descriptor($requestPath),'diagnostic'=>$stderr];
        put($root.'/controls.json',json_encode($report,JSON_PRETTY_PRINT|JSON_UNESCAPED_SLASHES|JSON_THROW_ON_ERROR)."\n");
    }
    foreach ($sourceInventory as $path=>$before) need(descriptor($path)===$before,'original frozen source changed');
    $report['original_source_unchanged']=true; $report['status']='passed-native-image-controls-oracle-pending';
} catch (Throwable $error) { $report['status']='failed'; $report['failure']=['type'=>$error::class,'message'=>$error->getMessage()]; fwrite(STDERR,$error->getMessage()."\n"); }
$report['finished_utc']=gmdate(DATE_ATOM); put($root.'/controls.json',json_encode($report,JSON_PRETTY_PRINT|JSON_UNESCAPED_SLASHES|JSON_THROW_ON_ERROR)."\n");
echo $report['status']."\n"; exit($report['status']==='passed-native-image-controls-oracle-pending'?0:1);
