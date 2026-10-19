<?php
declare(strict_types=1);
$sdk = dirname(__DIR__);
$source = is_file($sdk.'/tests/fake_api2.php') ? dirname($sdk, 2) : dirname($sdk, 4).'/pliego-fixture-security-001';
spl_autoload_register(static function(string $class) use ($sdk, $source): void {
    foreach (['Pliego\\Php\\'=>'php','Pliego\\Laravel\\'=>'laravel'] as $prefix=>$package) {
        if (str_starts_with($class,$prefix)) {
            $relative = str_replace('\\','/',substr($class,strlen($prefix))).'.php';
            $path = dirname($sdk).'/'.$package.'/src/'.$relative;
            if (!is_file($path)) { $path=$source.'/sdk/'.$package.'/src/'.$relative; }
            if (is_file($path)) { require $path; }
            return;
        }
    }
},true,true);
use Pliego\Php\RenderOptions;
use Pliego\Php\DocumentEngine;
use Pliego\Php\CliRenderer;
use Pliego\Php\Internal\Api2InputJob;
$checks=0;
function entryExpect(bool $ok,string $why):void { global $checks;if(!$ok){throw new RuntimeException($why);}++$checks; }
function entryReject(callable $f,string $why):void {global $checks;try{$f();}catch(InvalidArgumentException){++$checks;return;}throw new RuntimeException($why);}
entryExpect((new RenderOptions())->entrypoint==='document.html','default changed');
foreach(['','../a.html','a/../b.html','/tmp/a.html','C:/a.html','a\\b.html','a//b.html','CON.html','a/b.','https://example.test/a'] as $bad){
    entryReject(fn()=>new RenderOptions(entrypoint:$bad),'unsafe option accepted');
    entryReject(fn()=>Api2InputJob::stage('must-not-create-runtime','<p>x</p>',[],$bad),'unsafe stage accepted');
}
entryReject(fn()=>(new CliRenderer(['must-not-execute']))->render('','','','',new RenderOptions(entrypoint:'nested/document.html')),'API1 ignored entrypoint');
$root=sys_get_temp_dir().DIRECTORY_SEPARATOR.'pliego-entrypoint-'.bin2hex(random_bytes(5));mkdir($root,0700);
$css=$root.DIRECTORY_SEPARATOR.'style.css';$font=$root.DIRECTORY_SEPARATOR.'asset.txt';file_put_contents($css,'p {color:blue}');file_put_contents($font,'exact asset');
$engine=new DocumentEngine([PHP_BINARY,$source.'/sdk/php/tests/fake_api2.php'],$root.DIRECTORY_SEPARATOR.'jobs');
$html='<!doctype html><link rel="stylesheet" href="styles.css"><p data-path="../assets/value.txt">Exact HTML</p>';
$plain=$engine->render($html);
entryExpect($plain->metadata['request']['input']['entrypoint']==='document.html','default request changed');
$result=$engine->render($html,new RenderOptions(entrypoint:'long-statement/document.html'),['long-statement/styles.css'=>$css,'assets/value.txt'=>$font]);
entryExpect($result->metadata['request']['input']['entrypoint']==='long-statement/document.html','nested request mismatch');
entryExpect(file_get_contents($result->inputPath.'/long-statement/document.html')===$html,'HTML rewritten');
entryExpect(!file_exists($result->inputPath.'/document.html'),'unexpected default HTML alias');
entryExpect(file_get_contents($result->inputPath.'/long-statement/styles.css')===file_get_contents($css),'CSS changed');
entryExpect(file_get_contents($result->inputPath.'/assets/value.txt')==='exact asset','sibling asset changed');
$manifest=json_decode(file_get_contents($result->runtimeJobPath.'/input-manifest.json'),true,flags:JSON_THROW_ON_ERROR);
$entry=array_values(array_filter($manifest['entries'],fn($e)=>$e['path']==='long-statement/document.html'));
entryExpect(count($entry)===1 && $entry[0]['sha256']==='sha256:'.hash('sha256',$html) && $entry[0]['bytes']===strlen($html),'manifest HTML authority mismatch');
foreach(['long-statement/document.html','LONG-STATEMENT/DOCUMENT.HTML','long-statement','long-statement/document.html/child.txt'] as $collision){
    entryReject(fn()=>$engine->render($html,new RenderOptions(entrypoint:'long-statement/document.html'),[$collision=>$css]),'entrypoint asset collision accepted');
}
echo "PASS {$checks} entrypoint checks; fake API2, no native render; retained $root\n";
